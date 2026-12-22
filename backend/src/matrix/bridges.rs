//! Bridges in internal mode (docs/design/matrix-chat.md §17): the bridges
//! listed in `CHAT_SECRETS_DIR/bridges.json` and a client for their
//! provisioning API (mautrix bridgev2, `/_matrix/provision/v3/...`), which
//! Rave drives on the user's behalf so a user can link WhatsApp or Signal from
//! Rave's settings.
//!
//! The `display_and_wait` step (a QR or pairing code to show) is a long poll,
//! and closing it cancels the login at the bridge. So a background task holds
//! it open with no client timeout, issues it again after each refresh, and
//! sends every new step out as a [`LoginUpdate`] (the WebSocket's
//! `ChatBridgeLogin`). One login at a time per user and bridge.
//!
//! The shared secrets are read once at start and kept in memory; they are
//! never logged (the `Debug` of [`BridgeConfig`] hides them).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

/// Calls other than the long poll end after this.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The step types a browser may submit.
const INPUT_STEPS: [&str; 2] = ["user_input", "cookies"];
/// How long the outcome of an ended login is kept for `GET …/login`.
pub const FINISHED_RETENTION: Duration = Duration::from_secs(600);

/// One bridge as `bridges.json` lists it.
#[derive(Clone, Deserialize)]
pub struct BridgeConfig {
    pub id: String,
    pub name: String,
    pub provisioning_url: String,
    shared_secret: String,
    pub bot_mxid: String,
    pub ghost_prefix: String,
}

impl std::fmt::Debug for BridgeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeConfig")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("provisioning_url", &self.provisioning_url)
            .field("shared_secret", &"<hidden>")
            .field("bot_mxid", &self.bot_mxid)
            .field("ghost_prefix", &self.ghost_prefix)
            .finish()
    }
}

impl BridgeConfig {
    /// Whether a Matrix user is this bridge's bot or one of its ghosts.
    /// Ghosts are on the bot's server, with nothing but their id between
    /// the prefix and the server name (`@whatsapp_x:other.example` or
    /// `@whatsapp_x:evil:chat.example.com` is no ghost).
    pub fn is_bridge_user(&self, mxid: &str) -> bool {
        if mxid == self.bot_mxid {
            return true;
        }
        let Some((_, server)) = self.bot_mxid.split_once(':') else { return false };
        mxid.strip_prefix(&self.ghost_prefix)
            .and_then(|rest| rest.strip_suffix(server))
            .and_then(|id| id.strip_suffix(':'))
            .is_some_and(|id| !id.is_empty() && !id.contains(':'))
    }

    /// Whether a local part of ours would fall in this bridge's namespace.
    pub fn reserves_localpart(&self, localpart: &str) -> bool {
        let local = |mxid: &str| mxid.trim_start_matches('@').split(':').next().unwrap_or_default().to_string();
        let ghost = local(&self.ghost_prefix);
        localpart == local(&self.bot_mxid) || (!ghost.is_empty() && localpart.starts_with(&ghost))
    }
}

/// The bridge ghosts of the user's own network logins (from whoami): the
/// bridges name a login and its ghost after the same network user ID.
pub fn own_ghosts(cfg: &BridgeConfig, whoami: &Value, server_name: &str) -> Vec<String> {
    whoami["logins"]
        .as_array()
        .map(|logins| {
            logins
                .iter()
                .filter_map(|l| l["id"].as_str().filter(|id| !id.is_empty()))
                .map(|id| format!("{}{}:{server_name}", cfg.ghost_prefix, id.to_lowercase()))
                .collect()
        })
        .unwrap_or_default()
}

/// The user's network logins on a bridge (from whoami) by their ghost:
/// ghost → login key (`whatsapp:46700000000`, see [`super::mute::login_key`];
/// the network as rooms name it, `slack` for `slackgo`).
pub fn own_logins(cfg: &BridgeConfig, whoami: &Value, server_name: &str) -> Vec<(String, String)> {
    let network = super::rooms::canonical_network(whoami["network"]["network_id"].as_str().unwrap_or(&cfg.id)).to_string();
    whoami["logins"]
        .as_array()
        .map(|logins| {
            logins
                .iter()
                .filter_map(|l| l["id"].as_str().filter(|id| !id.is_empty()))
                .map(|id| (format!("{}{}:{server_name}", cfg.ghost_prefix, id.to_lowercase()), super::mute::login_key(&network, id)))
                .collect()
        })
        .unwrap_or_default()
}

/// The user's management room with the bridge's bot (whoami's
/// `management_room`), if the bridge names one.
pub fn management_room(whoami: &Value) -> Option<String> {
    whoami["management_room"].as_str().filter(|r| r.starts_with('!') && r.contains(':') && r.len() <= 255).map(str::to_string)
}

/// The login (whoami's `logins[].id`) to open a chat through from a room
/// the user's `room_logins` (login keys, see [`super::mute::login_key`])
/// are in: the first of those the bridge has, else its only login, else
/// `None` (the bridge's default).
pub fn login_for(whoami: &Value, room_logins: &[String]) -> Option<String> {
    let network = super::rooms::canonical_network(whoami["network"]["network_id"].as_str().unwrap_or_default()).to_string();
    let ids: Vec<&str> = whoami["logins"]
        .as_array()
        .map(|l| l.iter().filter_map(|l| l["id"].as_str().filter(|id| !id.is_empty())).collect())
        .unwrap_or_default();
    let matching = ids.iter().find(|id| room_logins.contains(&super::mute::login_key(&network, id)));
    match (matching, ids.as_slice()) {
        (Some(id), _) => Some(id.to_string()),
        (None, [one]) => Some(one.to_string()),
        _ => None,
    }
}

/// Parse and check `bridges.json`.
pub fn parse_bridges(text: &str) -> Result<Vec<BridgeConfig>, String> {
    let bridges: Vec<BridgeConfig> = serde_json::from_str(text).map_err(|e| format!("bridges.json: {e}"))?;
    let mut seen = std::collections::HashSet::new();
    for b in &bridges {
        let id_ok = !b.id.is_empty()
            && b.id.len() <= 32
            && b.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if !id_ok {
            return Err(format!("bridges.json: bad bridge id {:?}", b.id));
        }
        if !seen.insert(b.id.clone()) {
            return Err(format!("bridges.json: bridge {} is listed twice", b.id));
        }
        match url::Url::parse(&b.provisioning_url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") && u.host().is_some() => {}
            _ => return Err(format!("bridges.json: bridge {} has a bad provisioning_url", b.id)),
        }
        if b.shared_secret.trim().is_empty() {
            return Err(format!("bridges.json: bridge {} has no shared_secret", b.id));
        }
        if !b.bot_mxid.starts_with('@') || !b.bot_mxid.contains(':') {
            return Err(format!("bridges.json: bridge {} has a bad bot_mxid", b.id));
        }
        if !b.ghost_prefix.starts_with('@') || b.ghost_prefix.len() < 2 {
            return Err(format!("bridges.json: bridge {} has a bad ghost_prefix", b.id));
        }
    }
    Ok(bridges)
}

/// An error from the bridge: its HTTP status and Matrix-style error, or a
/// network failure (no status).
#[derive(Debug, Clone)]
pub struct ProvisionError {
    pub status: Option<u16>,
    pub errcode: Option<String>,
    pub message: String,
}

impl std::fmt::Display for ProvisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.status, &self.errcode) {
            (Some(s), Some(c)) => write!(f, "bridge said {s} {c}: {}", self.message),
            (Some(s), None) => write!(f, "bridge said {s}: {}", self.message),
            _ => write!(f, "bridge unreachable: {}", self.message),
        }
    }
}

impl ProvisionError {
    fn local(message: impl Into<String>) -> Self {
        Self { status: None, errcode: None, message: message.into() }
    }

    /// The bridge refused what the user sent (a 4xx), as opposed to failing.
    pub fn is_client_error(&self) -> bool {
        self.status.is_some_and(|s| (400..500).contains(&s))
    }

    /// The step as the browser sees it when a login ends with an error.
    fn as_step(&self) -> Value {
        json!({ "type": "error", "errcode": self.errcode, "error": self.message })
    }
}

/// Client for one bridge's provisioning API, authenticated with its shared
/// secret and acting for the Matrix user given with each call.
pub struct Provisioner {
    http: reqwest::Client,
    base: url::Url,
    secret: String,
}

impl Provisioner {
    pub fn new(cfg: &BridgeConfig) -> Result<Self, String> {
        // `provisioning_url` may name the bridge's root or its provisioning
        // prefix; the API lives under `/_matrix/provision`.
        let mut base = cfg.provisioning_url.trim_end_matches('/').to_string();
        if !base.ends_with("/_matrix/provision") {
            base.push_str("/_matrix/provision");
        }
        let base = url::Url::parse(&base).map_err(|e| format!("bridge {}: {e}", cfg.id))?;
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| format!("bridge {}: {e}", cfg.id))?;
        Ok(Self { http, base, secret: cfg.shared_secret.clone() })
    }

    fn url(&self, segments: &[&str], mxid: &str) -> url::Url {
        let mut u = self.base.clone();
        if let Ok(mut p) = u.path_segments_mut() {
            p.pop_if_empty().extend(segments);
        }
        u.query_pairs_mut().append_pair("user_id", mxid);
        u
    }

    /// One call; `timeout: None` holds it open as long as the bridge does.
    async fn call(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        mxid: &str,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<Value, ProvisionError> {
        self.call_url(method, self.url(segments, mxid), body, timeout).await
    }

    async fn call_url(
        &self,
        method: reqwest::Method,
        url: url::Url,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<Value, ProvisionError> {
        let mut req = self.http.request(method, url).bearer_auth(&self.secret);
        if let Some(b) = body {
            req = req.json(b);
        }
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        // Errors from reqwest carry the URL (user_id only), never the header.
        let resp = req.send().await.map_err(|e| ProvisionError::local(e.without_url().to_string()))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ProvisionError::local(e.without_url().to_string()))?;
        let value: Value = if text.trim().is_empty() { json!({}) } else { serde_json::from_str(&text).unwrap_or(json!({})) };
        if status.is_success() {
            return Ok(value);
        }
        Err(ProvisionError {
            status: Some(status.as_u16()),
            errcode: value["errcode"].as_str().map(str::to_string),
            message: value["error"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("error").to_string()),
        })
    }

    pub async fn whoami(&self, mxid: &str) -> Result<Value, ProvisionError> {
        self.call(reqwest::Method::GET, &["v3", "whoami"], mxid, None, Some(CALL_TIMEOUT)).await
    }

    pub async fn flows(&self, mxid: &str) -> Result<Value, ProvisionError> {
        self.call(reqwest::Method::GET, &["v3", "login", "flows"], mxid, None, Some(CALL_TIMEOUT)).await
    }

    pub async fn start(&self, mxid: &str, flow: &str) -> Result<Value, ProvisionError> {
        self.call(reqwest::Method::POST, &["v3", "login", "start", flow], mxid, None, Some(CALL_TIMEOUT)).await
    }

    /// Submit a step. `display_and_wait` is the long poll: no timeout.
    pub async fn step(
        &self,
        mxid: &str,
        login_id: &str,
        step_id: &str,
        kind: &str,
        body: Option<&Value>,
    ) -> Result<Value, ProvisionError> {
        let timeout = if kind == "display_and_wait" { None } else { Some(CALL_TIMEOUT) };
        self.call(reqwest::Method::POST, &["v3", "login", "step", login_id, step_id, kind], mxid, body, timeout).await
    }

    pub async fn cancel(&self, mxid: &str, login_id: &str) -> Result<Value, ProvisionError> {
        self.call(reqwest::Method::POST, &["v3", "login", "cancel", login_id], mxid, None, Some(CALL_TIMEOUT)).await
    }

    /// Log out one of the user's network logins (`user_login_id` from whoami).
    pub async fn logout(&self, mxid: &str, user_login_id: &str) -> Result<Value, ProvisionError> {
        self.call(reqwest::Method::POST, &["v3", "logout", user_login_id], mxid, None, Some(CALL_TIMEOUT)).await
    }

    /// Open the chat with one network user, made by the bridge when there
    /// is none (`create_dm`), through one of the user's logins (whoami's
    /// `logins[].id`; `None`: the bridge's default login). bridgev2 takes a
    /// ghost's Matrix ID as `identifier` (since mautrix-go v0.25,
    /// `provisionutil.ResolveIdentifier`). The reply's `dm_room_mxid` is the
    /// chat's room.
    pub async fn create_dm(&self, mxid: &str, identifier: &str, login_id: Option<&str>) -> Result<Value, ProvisionError> {
        let url = self.login_url(&["v3", "create_dm", identifier], mxid, login_id);
        self.call_url(reqwest::Method::POST, url, None, Some(CALL_TIMEOUT)).await
    }

    /// A URL for one of the user's logins (`None`: the bridge's default).
    fn login_url(&self, segments: &[&str], mxid: &str, login_id: Option<&str>) -> url::Url {
        let mut url = self.url(segments, mxid);
        if let Some(l) = login_id {
            url.query_pairs_mut().append_pair("login_id", l);
        }
        url
    }

    /// What the network offers for starting chats (`/v3/capabilities`):
    /// `resolve_identifier` (`create_dm`, `lookup_phone`, `lookup_email`,
    /// `lookup_username`, `contact_list`, `search`) and `group_creation`
    /// (by group type: `participants`, `name`, … with `allowed`,
    /// `required`, `min_length`, `max_length`).
    pub async fn capabilities(&self, mxid: &str) -> Result<Value, ProvisionError> {
        self.call(reqwest::Method::GET, &["v3", "capabilities"], mxid, None, Some(CALL_TIMEOUT)).await
    }

    /// People on the network by name (`search_users`): `{results: [person]}`,
    /// a person being `{id, name, avatar_url, identifiers, mxid, dm_room_mxid}`.
    pub async fn search_users(&self, mxid: &str, login_id: Option<&str>, query: &str) -> Result<Value, ProvisionError> {
        let url = self.login_url(&["v3", "search_users"], mxid, login_id);
        self.call_url(reqwest::Method::POST, url, Some(&json!({ "query": query })), Some(CALL_TIMEOUT)).await
    }

    /// The login's contacts (`contacts`): `{contacts: [person]}`.
    pub async fn contacts(&self, mxid: &str, login_id: Option<&str>) -> Result<Value, ProvisionError> {
        let url = self.login_url(&["v3", "contacts"], mxid, login_id);
        self.call_url(reqwest::Method::GET, url, None, Some(CALL_TIMEOUT)).await
    }

    /// One person by a phone number, address or user name
    /// (`resolve_identifier`, without opening a chat): a person, or a 404.
    pub async fn resolve_identifier(&self, mxid: &str, identifier: &str, login_id: Option<&str>) -> Result<Value, ProvisionError> {
        let url = self.login_url(&["v3", "resolve_identifier", identifier], mxid, login_id);
        self.call_url(reqwest::Method::GET, url, None, Some(CALL_TIMEOUT)).await
    }

    /// A new group of type `kind` (a key of the capabilities'
    /// `group_creation`) with `params` (`participants`: network user IDs or
    /// ghost Matrix IDs, `name: {name}`, …): `{id, mxid,
    /// failed_participants}`.
    pub async fn create_group(&self, mxid: &str, kind: &str, login_id: Option<&str>, params: &Value) -> Result<Value, ProvisionError> {
        let url = self.login_url(&["v3", "create_group", kind], mxid, login_id);
        self.call_url(reqwest::Method::POST, url, Some(params), Some(CALL_TIMEOUT)).await
    }
}

/// A new step of a running login, for the user's WebSocket.
#[derive(Debug, Clone)]
pub struct LoginUpdate {
    pub user: String,
    pub bridge: String,
    pub login_id: String,
    pub step: Value,
}

struct Bridge {
    cfg: BridgeConfig,
    prov: Provisioner,
}

/// The login in progress for one user and bridge.
struct Active {
    login_id: String,
    mxid: String,
    step: Value,
    generation: u64,
    poller: Option<tokio::task::JoinHandle<()>>,
}

impl Active {
    fn stop_poller(&mut self) {
        if let Some(p) = self.poller.take() {
            p.abort();
        }
    }
}

type Key = (String, String);

/// How a login ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    Error,
    Cancelled,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Complete => "complete",
            Outcome::Error => "error",
            Outcome::Cancelled => "cancelled",
        }
    }
}

/// An ended login, kept for [`FINISHED_RETENTION`].
struct Finished {
    login_id: String,
    outcome: Outcome,
    /// The last step, or the error as a step (`{type: "error", ...}`).
    step: Value,
    /// When it ended, ms since the epoch.
    at_ms: u64,
    at: std::time::Instant,
}

/// A login's state for `GET …/login`.
#[derive(Debug, Clone, PartialEq)]
pub enum LoginStatus {
    Running { login_id: String, step: Value },
    Finished { login_id: String, outcome: Outcome, step: Value, at_ms: u64 },
}

impl LoginStatus {
    pub fn to_json(&self) -> Value {
        match self {
            LoginStatus::Running { login_id, step } => json!({ "login_id": login_id, "step": step }),
            LoginStatus::Finished { login_id, outcome, step, at_ms } => json!({
                "login_id": login_id,
                "finished": { "result": outcome.as_str(), "step": step, "at": at_ms },
            }),
        }
    }
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The configured bridges and the logins running on them.
pub struct BridgeLogins {
    bridges: Vec<Bridge>,
    active: Mutex<HashMap<Key, Active>>,
    finished: Mutex<HashMap<Key, Finished>>,
    generation: AtomicU64,
    updates: mpsc::UnboundedSender<LoginUpdate>,
}

/// Why a login call failed.
#[derive(Debug)]
pub enum LoginError {
    UnknownBridge,
    /// No such login running for this user (or it moved on).
    NoLogin,
    /// The current step does not take input.
    WrongStep,
    Bridge(ProvisionError),
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginError::UnknownBridge => write!(f, "no such bridge"),
            LoginError::NoLogin => write!(f, "no such login in progress"),
            LoginError::WrongStep => write!(f, "this login step takes no input"),
            LoginError::Bridge(e) => write!(f, "{e}"),
        }
    }
}

fn step_type(step: &Value) -> &str {
    step["type"].as_str().unwrap_or_default()
}

impl BridgeLogins {
    pub fn new(configs: Vec<BridgeConfig>) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<LoginUpdate>), String> {
        let bridges = configs
            .into_iter()
            .map(|cfg| Ok(Bridge { prov: Provisioner::new(&cfg)?, cfg }))
            .collect::<Result<Vec<_>, String>>()?;
        let (tx, rx) = mpsc::unbounded_channel();
        Ok((
            Arc::new(Self { bridges, active: Mutex::new(HashMap::new()), finished: Mutex::new(HashMap::new()), generation: AtomicU64::new(0), updates: tx }),
            rx,
        ))
    }

    pub fn configs(&self) -> impl Iterator<Item = &BridgeConfig> {
        self.bridges.iter().map(|b| &b.cfg)
    }

    /// The bridge a Matrix user belongs to, if any (bot or ghost).
    pub fn bridge_of(&self, mxid: &str) -> Option<&BridgeConfig> {
        self.configs().find(|b| b.is_bridge_user(mxid))
    }

    fn bridge(&self, id: &str) -> Result<&Bridge, LoginError> {
        self.bridges.iter().find(|b| b.cfg.id == id).ok_or(LoginError::UnknownBridge)
    }

    pub fn provisioner(&self, id: &str) -> Option<&Provisioner> {
        self.bridges.iter().find(|b| b.cfg.id == id).map(|b| &b.prov)
    }

    /// The login in progress, if any: `(login_id, last step)`.
    pub fn current(&self, user: &str, bridge: &str) -> Option<(String, Value)> {
        let active = self.active.lock().unwrap();
        active.get(&(user.to_string(), bridge.to_string())).map(|a| (a.login_id.clone(), a.step.clone()))
    }

    /// The login in progress, else how the last one ended if that was less
    /// than [`FINISHED_RETENTION`] before `now`.
    pub fn status_at(&self, user: &str, bridge: &str, now: std::time::Instant) -> Option<LoginStatus> {
        if let Some((login_id, step)) = self.current(user, bridge) {
            return Some(LoginStatus::Running { login_id, step });
        }
        let key = (user.to_string(), bridge.to_string());
        let mut finished = self.finished.lock().unwrap();
        finished.retain(|_, f| now.saturating_duration_since(f.at) < FINISHED_RETENTION);
        finished.get(&key).map(|f| LoginStatus::Finished {
            login_id: f.login_id.clone(),
            outcome: f.outcome,
            step: f.step.clone(),
            at_ms: f.at_ms,
        })
    }

    pub fn status(&self, user: &str, bridge: &str) -> Option<LoginStatus> {
        self.status_at(user, bridge, std::time::Instant::now())
    }

    /// Note how a login ended.
    fn finish(&self, user: &str, bridge: &str, login_id: &str, outcome: Outcome, step: Value) {
        let f = Finished { login_id: login_id.to_string(), outcome, step, at_ms: epoch_ms(), at: std::time::Instant::now() };
        self.finished.lock().unwrap().insert((user.to_string(), bridge.to_string()), f);
    }

    /// Start a login with `flow`, cancelling one already in progress. Returns
    /// the first step (with `login_id`); a `display_and_wait` step is then
    /// held open in the background.
    pub async fn start(self: &Arc<Self>, user: &str, mxid: &str, bridge: &str, flow: &str) -> Result<Value, LoginError> {
        let b = self.bridge(bridge)?;
        self.cancel_current(user, bridge).await;
        let step = b.prov.start(mxid, flow).await.map_err(LoginError::Bridge)?;
        let login_id = step["login_id"].as_str().unwrap_or_default().to_string();
        if login_id.is_empty() {
            return Err(LoginError::Bridge(ProvisionError::local("the bridge gave no login id")));
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let mut active = self.active.lock().unwrap();
        let key = (user.to_string(), bridge.to_string());
        // A second start raced this one: it wins only if it got here first.
        if let Some(mut old) = active.remove(&key) {
            old.stop_poller();
        }
        let mut a = Active { login_id: login_id.clone(), mxid: mxid.to_string(), step: step.clone(), generation, poller: None };
        self.after_step(&mut a, user, bridge);
        if step_type(&step) != "complete" {
            active.insert(key.clone(), a);
            self.finished.lock().unwrap().remove(&key);
        } else {
            self.finish(user, bridge, &login_id, Outcome::Complete, step.clone());
        }
        Ok(step)
    }

    /// Submit the user's answer to a `user_input` or `cookies` step.
    pub async fn input(self: &Arc<Self>, user: &str, bridge: &str, login_id: &str, body: &Value) -> Result<Value, LoginError> {
        let b = self.bridge(bridge)?;
        let key = (user.to_string(), bridge.to_string());
        let (mxid, step_id, kind, generation) = {
            let active = self.active.lock().unwrap();
            let a = active.get(&key).filter(|a| a.login_id == login_id).ok_or(LoginError::NoLogin)?;
            let kind = step_type(&a.step).to_string();
            if !INPUT_STEPS.contains(&kind.as_str()) {
                return Err(LoginError::WrongStep);
            }
            (a.mxid.clone(), a.step["step_id"].as_str().unwrap_or_default().to_string(), kind, a.generation)
        };
        let result = b.prov.step(&mxid, login_id, &step_id, &kind, Some(body)).await;
        let mut active = self.active.lock().unwrap();
        let Some(a) = active.get_mut(&key).filter(|a| a.generation == generation) else {
            return Err(LoginError::NoLogin);
        };
        match result {
            Ok(step) => {
                a.step = step.clone();
                self.after_step(a, user, bridge);
                if step_type(&step) == "complete" {
                    active.remove(&key);
                    self.finish(user, bridge, login_id, Outcome::Complete, step.clone());
                }
                Ok(step)
            }
            // The user may try again (a wrong code, say); the bridge ends the
            // login itself when it gives up.
            Err(e) => Err(LoginError::Bridge(e)),
        }
    }

    /// Cancel a login in progress at the user's request.
    pub async fn cancel(&self, user: &str, bridge: &str, login_id: &str) -> Result<(), LoginError> {
        self.bridge(bridge)?;
        let key = (user.to_string(), bridge.to_string());
        let matches = self.active.lock().unwrap().get(&key).is_some_and(|a| a.login_id == login_id);
        if !matches {
            return Err(LoginError::NoLogin);
        }
        self.cancel_current(user, bridge).await;
        Ok(())
    }

    /// Cancel every login of a user (chat turned off).
    pub async fn cancel_all(&self, user: &str) {
        let ids: Vec<String> = self.bridges.iter().map(|b| b.cfg.id.clone()).collect();
        for id in ids {
            self.cancel_current(user, &id).await;
        }
    }

    /// The user is deleted: cancel their logins in progress and log every
    /// network login of `mxid` out of every bridge (the bridges then remove
    /// their linked devices from the networks). All bridges at once; a
    /// bridge that fails is logged and skipped. Returns the logins logged out.
    pub async fn logout_everywhere(&self, user: &str, mxid: &str) -> usize {
        self.cancel_all(user).await;
        let counts = futures::future::join_all(self.bridges.iter().map(|b| async move {
            let whoami = match b.prov.whoami(mxid).await {
                Ok(w) => w,
                Err(e) => {
                    tracing::warn!(bridge = %b.cfg.id, error = %e, "Bridge whoami failed; its logins were not logged out");
                    return 0;
                }
            };
            let ids: Vec<String> = whoami["logins"]
                .as_array()
                .map(|l| l.iter().filter_map(|l| l["id"].as_str().filter(|id| !id.is_empty()).map(str::to_string)).collect())
                .unwrap_or_default();
            let mut n = 0;
            for id in ids {
                match b.prov.logout(mxid, &id).await {
                    Ok(_) => n += 1,
                    Err(e) => tracing::warn!(bridge = %b.cfg.id, error = %e, "Bridge logout failed"),
                }
            }
            n
        }))
        .await;
        counts.into_iter().sum()
    }

    async fn cancel_current(&self, user: &str, bridge: &str) {
        let Some(mut a) = self.active.lock().unwrap().remove(&(user.to_string(), bridge.to_string())) else { return };
        // Tell the bridge first, then drop the long poll (which alone would
        // cancel it as well).
        if let Ok(b) = self.bridge(bridge)
            && let Err(e) = b.prov.cancel(&a.mxid, &a.login_id).await
        {
            tracing::debug!(bridge, error = %e, "Bridge login cancel");
        }
        a.stop_poller();
        self.finish(user, bridge, &a.login_id, Outcome::Cancelled, a.step.clone());
        tracing::info!(bridge, "Bridge login cancelled");
    }

    /// After a new step: hold a `display_and_wait` step open in the
    /// background. Call with the map locked.
    fn after_step(self: &Arc<Self>, a: &mut Active, user: &str, bridge: &str) {
        a.stop_poller();
        if step_type(&a.step) == "display_and_wait" {
            let this = Arc::clone(self);
            let (user, bridge, login_id, mxid) = (user.to_string(), bridge.to_string(), a.login_id.clone(), a.mxid.clone());
            let (generation, step_id) = (a.generation, a.step["step_id"].as_str().unwrap_or_default().to_string());
            a.poller = Some(tokio::spawn(async move {
                this.hold_open(user, bridge, login_id, mxid, step_id, generation).await;
            }));
        }
    }

    /// The long poll: wait on the step, publish what comes back, and wait
    /// again while it is still a step to show.
    async fn hold_open(&self, user: String, bridge: String, login_id: String, mxid: String, mut step_id: String, generation: u64) {
        let Ok(b) = self.bridge(&bridge) else { return };
        loop {
            let result = b.prov.step(&mxid, &login_id, &step_id, "display_and_wait", None).await;
            let key = (user.clone(), bridge.clone());
            let mut active = self.active.lock().unwrap();
            // Cancelled or replaced meanwhile: nothing to tell.
            let Some(a) = active.get_mut(&key).filter(|a| a.generation == generation) else { return };
            let step = match result {
                Ok(step) => step,
                Err(e) => {
                    tracing::info!(bridge, error = %e, "Bridge login ended");
                    active.remove(&key);
                    drop(active);
                    self.finish(&user, &bridge, &login_id, Outcome::Error, e.as_step());
                    self.publish(&user, &bridge, &login_id, e.as_step());
                    return;
                }
            };
            a.step = step.clone();
            // This task is the poller: it goes on by itself, not through
            // after_step (which would abort it).
            let kind = step_type(&step).to_string();
            if kind != "display_and_wait" {
                a.poller = None;
            }
            let complete = kind == "complete";
            if complete {
                tracing::info!(bridge, "Bridge login complete");
                active.remove(&key);
            }
            drop(active);
            if complete {
                self.finish(&user, &bridge, &login_id, Outcome::Complete, step.clone());
            }
            self.publish(&user, &bridge, &login_id, step.clone());
            if kind != "display_and_wait" {
                return;
            }
            step_id = step["step_id"].as_str().unwrap_or_default().to_string();
        }
    }

    fn publish(&self, user: &str, bridge: &str, login_id: &str, step: Value) {
        let _ = self.updates.send(LoginUpdate {
            user: user.to_string(),
            bridge: bridge.to_string(),
            login_id: login_id.to_string(),
            step,
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::atomic::AtomicUsize;

    const SECRET: &str = "test-secret";
    pub(crate) const ALICE: &str = "@alice:chat.example.com";

    pub(crate) fn bridges_json(url: &str) -> String {
        json!([{
            "id": "whatsapp", "name": "WhatsApp", "provisioning_url": url, "shared_secret": SECRET,
            "bot_mxid": "@whatsappbot:chat.example.com", "ghost_prefix": "@whatsapp_",
        }])
        .to_string()
    }

    #[test]
    fn parses_bridges_json() {
        let b = parse_bridges(&bridges_json("http://whatsapp:29318")).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].id, "whatsapp");
        assert!(b[0].is_bridge_user("@whatsappbot:chat.example.com"));
        assert!(b[0].is_bridge_user("@whatsapp_46700000000:chat.example.com"));
        assert!(!b[0].is_bridge_user("@alice:chat.example.com"));
        assert!(!b[0].is_bridge_user("@whatsapp_46700000000:other.example.com"), "another server's user");
        assert!(!b[0].is_bridge_user("@whatsapp_x:other.example:chat.example.com"));
        assert!(!b[0].is_bridge_user("@whatsapp_:chat.example.com"));
        assert!(b[0].reserves_localpart("whatsappbot"));
        assert!(b[0].reserves_localpart("whatsapp_1"));
        assert!(!b[0].reserves_localpart("alice"));
        // The secret stays out of Debug.
        assert!(!format!("{:?}", b[0]).contains(SECRET));
    }

    #[test]
    fn rejects_bad_bridges_json() {
        assert!(parse_bridges("{}").is_err());
        assert!(parse_bridges("not json").is_err());
        let good: Value = serde_json::from_str(&bridges_json("http://w:1")).unwrap();
        let two = json!([good[0], good[0]]);
        assert!(parse_bridges(&two.to_string()).unwrap_err().contains("twice"));
        for (field, bad) in [
            ("shared_secret", " "),
            ("provisioning_url", "ftp://w"),
            ("provisioning_url", "not a url"),
            ("id", "Whats App"),
            ("bot_mxid", "whatsappbot"),
            ("ghost_prefix", "whatsapp_"),
        ] {
            let mut v = good.clone();
            v[0][field] = json!(bad);
            assert!(parse_bridges(&v.to_string()).is_err(), "{field} = {bad:?} accepted");
        }
        assert!(parse_bridges("[]").unwrap().is_empty());
    }

    /// What the mock bridge saw and how it behaves.
    #[derive(Default)]
    pub(crate) struct Mock {
        /// display_and_wait calls answered so far.
        waits: AtomicUsize,
        /// Long polls the client dropped before an answer.
        dropped: AtomicUsize,
        cancels: AtomicUsize,
        pub(crate) logouts: Mutex<Vec<String>>,
        inputs: Mutex<Vec<Value>>,
        /// create_group calls: (type, login_id, body).
        pub(crate) groups: Mutex<Vec<(String, Option<String>, Value)>>,
        /// Answer the long poll after this long (refresh), this many times,
        /// then hang.
        refreshes: usize,
        refresh_after: Duration,
        /// After the refreshes, end the login with an error instead of hanging.
        fail: bool,
    }

    #[derive(Deserialize)]
    struct UserQ {
        user_id: String,
    }

    #[derive(Deserialize)]
    struct DmQ {
        user_id: String,
        login_id: Option<String>,
    }

    fn authorised(h: &HeaderMap, q: &UserQ) -> Result<(), (StatusCode, Json<Value>)> {
        let ok = h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {SECRET}"));
        if !ok {
            return Err((StatusCode::UNAUTHORIZED, Json(json!({"errcode": "M_UNKNOWN_TOKEN", "error": "bad secret"}))));
        }
        if q.user_id != ALICE {
            return Err((StatusCode::FORBIDDEN, Json(json!({"errcode": "M_FORBIDDEN", "error": "user"}))));
        }
        Ok(())
    }

    struct DropGuard(Arc<Mock>, bool);
    impl Drop for DropGuard {
        fn drop(&mut self) {
            if !self.1 {
                self.0.dropped.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    fn qr(n: usize) -> Value {
        json!({"login_id": "L1", "type": "display_and_wait", "step_id": "fi.mau.whatsapp.login.qr",
               "display_and_wait": {"type": "qr", "data": format!("qr-{n}")}})
    }

    pub(crate) async fn mock(m: Arc<Mock>) -> String {
        let app = Router::new()
            .route("/_matrix/provision/v3/whoami", get(|h: HeaderMap, Query(q): Query<UserQ>| async move {
                authorised(&h, &q)?;
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({"logins": [{"id": "46700000000", "name": "+46 70 000 00 00", "state": {"state_event": "CONNECTED"}}]})))
            }))
            .route("/_matrix/provision/v3/login/flows", get(|h: HeaderMap, Query(q): Query<UserQ>| async move {
                authorised(&h, &q)?;
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({"flows": [{"id": "qr", "name": "QR"}, {"id": "phone", "name": "Pairing code"}]})))
            }))
            .route("/_matrix/provision/v3/login/start/{flow}", post(|h: HeaderMap, Query(q): Query<UserQ>, Path(flow): Path<String>| async move {
                authorised(&h, &q)?;
                Ok::<_, (StatusCode, Json<Value>)>(Json(match flow.as_str() {
                    "qr" => qr(0),
                    "phone" => json!({"login_id": "L2", "type": "user_input", "step_id": "fi.mau.whatsapp.login.phone",
                                      "user_input": {"fields": [{"type": "phone_number", "id": "phone_number"}]}}),
                    _ => return Err((StatusCode::NOT_FOUND, Json(json!({"errcode": "M_NOT_FOUND", "error": "no such flow"})))),
                }))
            }))
            .route("/_matrix/provision/v3/login/step/{login}/{step}/{kind}", post(
                |State(m): State<Arc<Mock>>, h: HeaderMap, Query(q): Query<UserQ>, Path((login, _step, kind)): Path<(String, String, String)>, body: Option<Json<Value>>| async move {
                    authorised(&h, &q)?;
                    match kind.as_str() {
                        "display_and_wait" => {
                            let mut guard = DropGuard(m.clone(), false);
                            let n = m.waits.load(Ordering::SeqCst);
                            if n >= m.refreshes && m.fail {
                                guard.1 = true;
                                return Err((StatusCode::BAD_REQUEST, Json(json!({"errcode": "FI.MAU.LOGIN_TIMEOUT", "error": "timed out"}))));
                            }
                            if n >= m.refreshes {
                                // Hang until the client gives up.
                                std::future::pending::<()>().await;
                            }
                            tokio::time::sleep(m.refresh_after).await;
                            guard.1 = true;
                            let n = m.waits.fetch_add(1, Ordering::SeqCst) + 1;
                            if login == "L2" {
                                return Ok(Json(json!({"login_id": "L2", "type": "complete", "step_id": "done", "complete": {"user_login_id": "46700000000"}})));
                            }
                            Ok(Json(qr(n)))
                        }
                        "user_input" => {
                            let b = body.map(|b| b.0).unwrap_or_default();
                            m.inputs.lock().unwrap().push(b.clone());
                            if b["phone_number"] == "bad" {
                                return Err((StatusCode::BAD_REQUEST, Json(json!({"errcode": "FI.MAU.BAD_PHONE", "error": "bad number"}))));
                            }
                            Ok(Json(json!({"login_id": "L2", "type": "display_and_wait", "step_id": "fi.mau.whatsapp.login.code",
                                           "display_and_wait": {"type": "code", "data": "ABCD-EFGH"}})))
                        }
                        _ => Err((StatusCode::BAD_REQUEST, Json(json!({"errcode": "M_BAD_JSON", "error": "kind"})))),
                    }
                }))
            .route("/_matrix/provision/v3/login/cancel/{login}", post(|State(m): State<Arc<Mock>>, h: HeaderMap, Query(q): Query<UserQ>| async move {
                authorised(&h, &q)?;
                m.cancels.fetch_add(1, Ordering::SeqCst);
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({})))
            }))
            .route("/_matrix/provision/v3/create_dm/{identifier}", post(|h: HeaderMap, Query(q): Query<DmQ>, Path(identifier): Path<String>| async move {
                authorised(&h, &UserQ { user_id: q.user_id })?;
                if identifier != "@whatsapp_46700000002:chat.example.com" {
                    return Err((StatusCode::NOT_FOUND, Json(json!({"errcode": "M_NOT_FOUND", "error": "Identifier not found"}))));
                }
                Ok((StatusCode::CREATED, Json(json!({"id": "46700000002", "mxid": identifier, "dm_room_mxid": "!dm:chat.example.com", "login": q.login_id}))))
            }))
            .route("/_matrix/provision/v3/capabilities", get(|h: HeaderMap, Query(q): Query<UserQ>| async move {
                authorised(&h, &q)?;
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({
                    "resolve_identifier": {"create_dm": true, "lookup_phone": true, "contact_list": true, "search": false},
                    "group_creation": {"group": {"type_description": "group", "participants": {"allowed": true, "required": true, "min_length": 1, "max_length": 255}, "name": {"allowed": true}}}
                })))
            }))
            .route("/_matrix/provision/v3/contacts", get(|h: HeaderMap, Query(q): Query<DmQ>| async move {
                authorised(&h, &UserQ { user_id: q.user_id })?;
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({"contacts": [
                    {"id": "46700000002", "name": "Bo Example", "identifiers": ["tel:+46700000002"], "mxid": "@whatsapp_46700000002:chat.example.com"},
                    {"id": "46700000003", "name": "Cy Example", "identifiers": ["tel:+46700000003"], "login": q.login_id}
                ]})))
            }))
            .route("/_matrix/provision/v3/search_users", post(|h: HeaderMap, Query(q): Query<DmQ>, Json(b): Json<Value>| async move {
                authorised(&h, &UserQ { user_id: q.user_id })?;
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({"results": [{"id": "u1", "name": format!("found {}", b["query"].as_str().unwrap_or_default())}]})))
            }))
            .route("/_matrix/provision/v3/resolve_identifier/{identifier}", get(|h: HeaderMap, Query(q): Query<DmQ>, Path(identifier): Path<String>| async move {
                authorised(&h, &UserQ { user_id: q.user_id })?;
                if identifier != "+46700000004" {
                    return Err((StatusCode::NOT_FOUND, Json(json!({"errcode": "M_NOT_FOUND", "error": "Identifier not found"}))));
                }
                Ok(Json(json!({"id": "46700000004", "name": "Di Example", "mxid": "@whatsapp_46700000004:chat.example.com"})))
            }))
            .route("/_matrix/provision/v3/create_group/{kind}", post(|State(m): State<Arc<Mock>>, h: HeaderMap, Query(q): Query<DmQ>, Path(kind): Path<String>, Json(b): Json<Value>| async move {
                authorised(&h, &UserQ { user_id: q.user_id })?;
                if kind != "group" {
                    return Err((StatusCode::BAD_REQUEST, Json(json!({"errcode": "M_UNRECOGNIZED", "error": "Unrecognized group type"}))));
                }
                m.groups.lock().unwrap().push((kind, q.login_id, b));
                Ok(Json(json!({"id": "g1", "mxid": "!group:chat.example.com"})))
            }))
            .route("/_matrix/provision/v3/logout/{id}", post(|State(m): State<Arc<Mock>>, h: HeaderMap, Query(q): Query<UserQ>, Path(id): Path<String>| async move {
                authorised(&h, &q)?;
                m.logouts.lock().unwrap().push(id);
                Ok::<_, (StatusCode, Json<Value>)>(Json(json!({})))
            }))
            .with_state(m);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    async fn setup(m: Arc<Mock>) -> (Arc<BridgeLogins>, mpsc::UnboundedReceiver<LoginUpdate>) {
        let url = mock(m).await;
        BridgeLogins::new(parse_bridges(&bridges_json(&url)).unwrap()).unwrap()
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<LoginUpdate>) -> LoginUpdate {
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an update").expect("open channel")
    }

    #[tokio::test]
    async fn provisioner_calls_and_errors() {
        let m = Arc::new(Mock::default());
        let (logins, _rx) = setup(m.clone()).await;
        let p = logins.provisioner("whatsapp").unwrap();
        assert_eq!(p.whoami(ALICE).await.unwrap()["logins"][0]["id"], "46700000000");
        assert_eq!(p.flows(ALICE).await.unwrap()["flows"][1]["id"], "phone");
        let e = p.start(ALICE, "nope").await.unwrap_err();
        assert_eq!((e.status, e.errcode.as_deref()), (Some(404), Some("M_NOT_FOUND")));
        assert!(e.is_client_error());
        let e = p.whoami("@bob:chat.example.com").await.unwrap_err();
        assert_eq!(e.status, Some(403));
        p.logout(ALICE, "46700000000").await.unwrap();
        assert_eq!(*m.logouts.lock().unwrap(), vec!["46700000000".to_string()]);
        // A chat with a ghost, through a given login or the default one.
        let dm = p.create_dm(ALICE, "@whatsapp_46700000002:chat.example.com", Some("46700000000")).await.unwrap();
        assert_eq!((dm["dm_room_mxid"].as_str(), dm["login"].as_str()), (Some("!dm:chat.example.com"), Some("46700000000")));
        let dm = p.create_dm(ALICE, "@whatsapp_46700000002:chat.example.com", None).await.unwrap();
        assert!(dm["login"].is_null());
        let e = p.create_dm(ALICE, "@whatsapp_1:chat.example.com", None).await.unwrap_err();
        assert_eq!(e.status, Some(404));
        // Starting chats: what the network offers, its people, a group.
        let caps = p.capabilities(ALICE).await.unwrap();
        assert_eq!(caps["resolve_identifier"]["contact_list"], true);
        let contacts = p.contacts(ALICE, Some("46700000000")).await.unwrap();
        assert_eq!(contacts["contacts"][1]["login"], "46700000000");
        let found = p.search_users(ALICE, None, "bo ex").await.unwrap();
        assert_eq!(found["results"][0]["name"], "found bo ex");
        let one = p.resolve_identifier(ALICE, "+46700000004", None).await.unwrap();
        assert_eq!(one["mxid"], "@whatsapp_46700000004:chat.example.com");
        assert_eq!(p.resolve_identifier(ALICE, "+1", None).await.unwrap_err().status, Some(404));
        // An identifier with a slash stays one path segment.
        assert_eq!(p.resolve_identifier(ALICE, "a/b", None).await.unwrap_err().status, Some(404));
        let params = json!({"participants": ["@whatsapp_46700000002:chat.example.com", "46700000003"], "name": {"name": "Trip"}});
        let g = p.create_group(ALICE, "group", Some("46700000000"), &params).await.unwrap();
        assert_eq!(g["mxid"], "!group:chat.example.com");
        assert_eq!(*m.groups.lock().unwrap(), vec![("group".to_string(), Some("46700000000".to_string()), params.clone())]);
        assert_eq!(p.create_group(ALICE, "channel", None, &params).await.unwrap_err().status, Some(400));

        // A wrong secret is refused, and the error does not echo it.
        let mut cfg = parse_bridges(&bridges_json(p.base.as_str())).unwrap().remove(0);
        cfg.shared_secret = "wrong".into();
        let e = Provisioner::new(&cfg).unwrap().whoami(ALICE).await.unwrap_err();
        assert_eq!(e.status, Some(401));
        assert!(!e.to_string().contains(SECRET));

        // An unreachable bridge is a local error.
        cfg.provisioning_url = "http://127.0.0.1:1".into();
        let e = Provisioner::new(&cfg).unwrap().whoami(ALICE).await.unwrap_err();
        assert_eq!(e.status, None);
    }

    #[tokio::test]
    async fn qr_login_long_poll_is_held_open_and_reissued() {
        // Three refreshes 50 ms apart, then the poll hangs (no scan).
        let m = Arc::new(Mock { refreshes: 3, refresh_after: Duration::from_millis(50), ..Default::default() });
        let (logins, mut rx) = setup(m.clone()).await;
        let first = logins.start("u1", ALICE, "whatsapp", "qr").await.unwrap();
        assert_eq!(first["display_and_wait"]["data"], "qr-0");
        for n in 1..=3 {
            let u = next(&mut rx).await;
            assert_eq!((u.user.as_str(), u.bridge.as_str(), u.login_id.as_str()), ("u1", "whatsapp", "L1"));
            assert_eq!(u.step["display_and_wait"]["data"], format!("qr-{n}"));
        }
        // Now held open well past any short client timeout: not dropped.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(m.dropped.load(Ordering::SeqCst), 0);
        assert_eq!(logins.current("u1", "whatsapp").unwrap().1["display_and_wait"]["data"], "qr-3");

        // A wrong login id is refused; the right one cancels at the bridge
        // and closes the long poll.
        assert!(matches!(logins.cancel("u1", "whatsapp", "L9").await, Err(LoginError::NoLogin)));
        logins.cancel("u1", "whatsapp", "L1").await.unwrap();
        assert_eq!(m.cancels.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(m.dropped.load(Ordering::SeqCst), 1);
        assert!(logins.current("u1", "whatsapp").is_none());
        assert!(rx.try_recv().is_err(), "nothing published after a cancel");
        // The outcome is kept for a while, then forgotten.
        let s = logins.status("u1", "whatsapp").unwrap();
        assert!(matches!(&s, LoginStatus::Finished { login_id, outcome: Outcome::Cancelled, step, .. }
            if login_id == "L1" && step["display_and_wait"]["data"] == "qr-3"));
        assert_eq!(s.to_json()["finished"]["result"], "cancelled");
        let later = std::time::Instant::now() + FINISHED_RETENTION + Duration::from_secs(1);
        assert!(logins.status_at("u1", "whatsapp", later).is_none());
        assert!(logins.status("u1", "whatsapp").is_none());
        assert!(logins.status("u2", "whatsapp").is_none());
    }

    #[tokio::test]
    async fn login_outcomes_are_kept() {
        // Running, then an error from the bridge ends it.
        let m = Arc::new(Mock { refreshes: 1, refresh_after: Duration::from_millis(50), fail: true, ..Default::default() });
        let (logins, mut rx) = setup(m.clone()).await;
        assert!(logins.status("u1", "whatsapp").is_none(), "none before any login");
        logins.start("u1", ALICE, "whatsapp", "qr").await.unwrap();
        let running = logins.status("u1", "whatsapp").unwrap().to_json();
        assert_eq!((running["login_id"].as_str(), running["step"]["type"].as_str()), (Some("L1"), Some("display_and_wait")));
        assert!(running.get("finished").is_none());
        assert_eq!(next(&mut rx).await.step["display_and_wait"]["data"], "qr-1");
        let err = next(&mut rx).await;
        assert_eq!(err.step["type"], "error");
        let j = logins.status("u1", "whatsapp").unwrap().to_json();
        assert_eq!(j["login_id"], "L1");
        assert_eq!(j["finished"]["result"], "error");
        assert_eq!(j["finished"]["step"]["errcode"], "FI.MAU.LOGIN_TIMEOUT");
        assert!(j["finished"]["at"].as_u64().unwrap() > 0);
        assert!(j.get("step").is_none());
        // A new login replaces the old outcome.
        logins.start("u1", ALICE, "whatsapp", "phone").await.unwrap();
        assert!(matches!(logins.status("u1", "whatsapp"), Some(LoginStatus::Running { .. })));

        // Complete.
        let m = Arc::new(Mock { refreshes: 1, refresh_after: Duration::from_millis(50), ..Default::default() });
        let (logins, mut rx) = setup(m).await;
        logins.start("u1", ALICE, "whatsapp", "phone").await.unwrap();
        logins.input("u1", "whatsapp", "L2", &json!({"phone_number": "+46700000000"})).await.unwrap();
        assert_eq!(next(&mut rx).await.step["type"], "complete");
        let j = logins.status("u1", "whatsapp").unwrap().to_json();
        assert_eq!((j["login_id"].as_str(), j["finished"]["result"].as_str()), (Some("L2"), Some("complete")));
        assert_eq!(j["finished"]["step"]["complete"]["user_login_id"], "46700000000");
    }

    #[test]
    fn login_to_open_a_chat_through() {
        let w = json!({"network": {"network_id": "slackgo"}, "logins": [{"id": "T1-U1"}, {"id": "T2-U2"}]});
        assert_eq!(login_for(&w, &["slack:t2-u2".to_string()]).as_deref(), Some("T2-U2"));
        // Several and none named: the bridge's default.
        assert_eq!(login_for(&w, &[]), None);
        assert_eq!(login_for(&w, &["slack:t9-u9".to_string()]), None);
        let one = json!({"network": {"network_id": "whatsapp"}, "logins": [{"id": "46700000000"}]});
        assert_eq!(login_for(&one, &[]).as_deref(), Some("46700000000"));
        assert_eq!(login_for(&json!({}), &[]), None);
    }

    #[test]
    fn own_ghosts_from_whoami() {
        let cfg = parse_bridges(&bridges_json("http://w:1")).unwrap().remove(0);
        let w = json!({"logins": [{"id": "46700000000"}, {"id": ""}, {"name": "x"}]});
        assert_eq!(own_ghosts(&cfg, &w, "chat.example.com"), vec!["@whatsapp_46700000000:chat.example.com"]);
        assert!(own_ghosts(&cfg, &json!({}), "chat.example.com").is_empty());
        let w = json!({"network": {"network_id": "whatsapp"}, "logins": [{"id": "46700000000"}, {"id": "46700000001"}]});
        assert_eq!(
            own_logins(&cfg, &w, "chat.example.com"),
            vec![
                ("@whatsapp_46700000000:chat.example.com".to_string(), "whatsapp:46700000000".to_string()),
                ("@whatsapp_46700000001:chat.example.com".to_string(), "whatsapp:46700000001".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn phone_login_takes_input_then_completes() {
        let m = Arc::new(Mock { refreshes: 1, refresh_after: Duration::from_millis(300), ..Default::default() });
        let (logins, mut rx) = setup(m.clone()).await;
        let first = logins.start("u1", ALICE, "whatsapp", "phone").await.unwrap();
        assert_eq!(first["type"], "user_input");
        assert!(matches!(logins.input("u1", "whatsapp", "L9", &json!({})).await, Err(LoginError::NoLogin)));
        // The bridge refuses a bad number; the login stays for another try.
        let e = logins.input("u1", "whatsapp", "L2", &json!({"phone_number": "bad"})).await.unwrap_err();
        assert!(matches!(e, LoginError::Bridge(ref p) if p.is_client_error()));
        let code = logins.input("u1", "whatsapp", "L2", &json!({"phone_number": "+46700000000"})).await.unwrap();
        assert_eq!(code["display_and_wait"]["data"], "ABCD-EFGH");
        assert_eq!(m.inputs.lock().unwrap().last().unwrap()["phone_number"], "+46700000000");
        // A display step takes no input.
        assert!(matches!(logins.input("u1", "whatsapp", "L2", &json!({})).await, Err(LoginError::WrongStep)));
        let done = next(&mut rx).await;
        assert_eq!(done.step["type"], "complete");
        assert_eq!(done.step["complete"]["user_login_id"], "46700000000");
        assert!(logins.current("u1", "whatsapp").is_none());
    }

    #[tokio::test]
    async fn new_start_replaces_and_cancel_all_cancels() {
        let m = Arc::new(Mock { refreshes: 0, ..Default::default() });
        let (logins, mut rx) = setup(m.clone()).await;
        logins.start("u1", ALICE, "whatsapp", "qr").await.unwrap();
        logins.start("u1", ALICE, "whatsapp", "qr").await.unwrap();
        assert_eq!(m.cancels.load(Ordering::SeqCst), 1, "the first login was cancelled");
        logins.cancel_all("u1").await;
        assert_eq!(m.cancels.load(Ordering::SeqCst), 2);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(m.dropped.load(Ordering::SeqCst), 2);
        assert!(logins.current("u1", "whatsapp").is_none());
        assert!(rx.try_recv().is_err());
        assert!(matches!(logins.start("u1", ALICE, "signal", "qr").await, Err(LoginError::UnknownBridge)));
    }

    #[tokio::test]
    async fn logout_everywhere_logs_out_every_login_and_cancels() {
        let m = Arc::new(Mock { refreshes: 0, ..Default::default() });
        let (logins, _rx) = setup(m.clone()).await;
        logins.start("u1", ALICE, "whatsapp", "qr").await.unwrap();
        assert_eq!(logins.logout_everywhere("u1", ALICE).await, 1);
        assert_eq!(*m.logouts.lock().unwrap(), ["46700000000"]);
        assert_eq!(m.cancels.load(Ordering::SeqCst), 1, "the login in progress was cancelled");
        assert!(logins.current("u1", "whatsapp").is_none());
        // A bridge that refuses whoami: nothing logged out, no error.
        assert_eq!(logins.logout_everywhere("u2", "@bob:chat.example.com").await, 0);
        assert_eq!(m.logouts.lock().unwrap().len(), 1);
    }
}
