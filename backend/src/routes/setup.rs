//! First-run setup: on a server with a user directory
//! (`USER_DIRECTORY_COMMAND`) and no users at all, the web app shows
//! "Create the first administrator" instead of the sign-in, so installs
//! without a shell (CasaOS, ZimaOS, other app stores) need no
//! `rave-stack adduser`.
//!
//! - The page needs the setup code that the server prints in its log at
//!   start (and again when the page is first asked for): whoever reaches a
//!   fresh install over the network cannot take it over without also being
//!   able to read the server's log. The code is new on every start (about 99
//!   bits), compared in constant time, and the route is rate-limited per
//!   address like the sign-in. There is no limit for everyone together: it
//!   would let anyone keep the owner out, and guessing 99 bits is hopeless.
//! - Only while the user list is empty: the list is read under one lock
//!   (also by the page's status check, which would otherwise see the new user
//!   before the marker names them), and again just before the user is added,
//!   so two requests at once make one administrator, and the other is
//!   refused. The status check keeps the list's answer a few seconds, so
//!   asking for the page cannot run the helper over and over.
//! - A helper that fails after it wrote the user (a timeout, say) is asked
//!   for the list again: if the login is there, it was made.
//! - The user is added through the user directory helper, as Administration
//!   → Users does (the stack's helper writes Dovecot's passwd file the same
//!   way `rave-stack adduser` does).
//! - Afterwards `DATA_DIR/first-admin.json` closes the page for good, also
//!   when the users are later removed. A server found with users closes it
//!   too. The file is written to a temporary file and renamed into place.
//!   It names the administrator only when RAVE_ADMINS was empty at setup, who
//!   is then one while RAVE_ADMINS stays empty (`AppConfig::is_admin`); with
//!   RAVE_ADMINS set, the page only makes a login it names. Deleting that user
//!   under Administration → Users takes the name out of the file.
//! - Never in the demo, and not without a user directory.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::auth::password_change::{self, ChangeError};
use crate::config::AppConfig;
use crate::db::server;
use crate::error::codes;
use crate::routes::AppServices;
use crate::routes::admin::{self, AdminState};
use crate::routes::auth::json_error;

/// The file that closes the page for good, in DATA_DIR.
pub const MARKER: &str = "first-admin.json";
/// Characters of the setup code (in groups of four): about 99 bits from an
/// alphabet without look-alikes, lower case so it is easy to type.
const CODE_CHARS: usize = 20;
const CODE_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
/// How long the status check keeps the user list's answer (empty, or an
/// error), so the unauthenticated `GET /api/setup` cannot fork the helper
/// on every request.
pub const STATUS_CACHE: Duration = Duration::from_secs(5);

/// What the page knows of the first run (kept in [`AdminState`]).
#[derive(Default)]
pub struct FirstRun {
    code: OnceLock<String>,
    /// Every read of the user list and the addition, one at a time.
    lock: tokio::sync::Mutex<()>,
    closed: AtomicBool,
    announced: AtomicBool,
    /// The status check's last answer (see [`STATUS_CACHE`]): `Ok(())` for
    /// an empty list, or the helper's error.
    last_check: Mutex<Option<(Instant, Result<(), String>)>>,
}

impl std::fmt::Debug for FirstRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirstRun").field("closed", &self.closed.load(Ordering::Relaxed)).finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize, Debug)]
struct Marker {
    /// The administrator the page made; `None` when it closed because the
    /// server had users already.
    login: Option<String>,
    at: i64,
}

fn marker_path(config: &AppConfig) -> PathBuf {
    PathBuf::from(&config.data_dir).join(MARKER)
}

/// Whether the page could exist on this server at all.
fn possible(config: &AppConfig) -> bool {
    !config.demo.mode && config.user_directory_command.is_some()
}

fn read_marker(config: &AppConfig) -> Option<Result<Marker, String>> {
    let raw = std::fs::read(marker_path(config)).ok()?;
    Some(serde_json::from_slice::<Marker>(&raw).map_err(|e| e.to_string()))
}

/// Write the marker: a temporary file, synced, then renamed into place (no
/// empty or half-written file after a crash). Without `replace`, an existing
/// marker is kept (and the new one dropped).
fn write_marker(config: &AppConfig, marker: &Marker, replace: bool) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = marker_path(config);
    let tmp = PathBuf::from(&config.data_dir).join(format!("{MARKER}.tmp"));
    let body = serde_json::to_vec_pretty(marker).map_err(std::io::Error::other)?;
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(&body)?;
    f.sync_all()?;
    drop(f);
    let placed = if replace {
        std::fs::rename(&tmp, &path)
    } else {
        // A link fails when the marker exists: the existing one stays.
        match std::fs::hard_link(&tmp, &path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        }
    };
    let _ = std::fs::remove_file(&tmp);
    placed?;
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

/// At start: the administrator the page made earlier, if any (an
/// administrator while RAVE_ADMINS is empty).
pub fn load(config: &AppConfig) {
    if config.demo.mode {
        return;
    }
    match read_marker(config) {
        None => {}
        Some(Ok(m)) => config.first_admin.set(m.login),
        Some(Err(e)) => tracing::error!(error = %e, file = MARKER, "First-run setup: unreadable file (the page stays closed)"),
    }
}

/// The user `login` was deleted under Administration → Users: if the page
/// made them, the marker no longer names them, so the login cannot become
/// an administrator again by RAVE_ADMINS being emptied after someone else
/// got it.
pub fn forget_admin(config: &AppConfig, login: &str) {
    let login = login.trim().to_lowercase();
    if config.first_admin.get().as_deref() != Some(login.as_str()) {
        return;
    }
    config.first_admin.set(None);
    let marker = Marker { login: None, at: chrono::Utc::now().timestamp() };
    match write_marker(config, &marker, true) {
        Ok(()) => tracing::info!(user = %login, file = MARKER, "First-run setup: the deleted user is no longer the first administrator"),
        Err(e) => tracing::error!(
            error = %e,
            user = %login,
            "First-run setup: could not take the deleted user out of {MARKER}; remove the login from that file, \
             or they are an administrator again after a restart whenever RAVE_ADMINS is empty"
        ),
    }
}

impl FirstRun {
    /// The setup code of this process.
    pub fn code(&self) -> &str {
        self.code.get_or_init(|| {
            let mut rng = rand::rng();
            let chars: Vec<char> =
                (0..CODE_CHARS).map(|_| CODE_ALPHABET[rng.random_range(0..CODE_ALPHABET.len())] as char).collect();
            chars.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-")
        })
    }

    /// The code as typed or pasted: without spaces and dashes, any case.
    fn code_matches(&self, given: &str) -> bool {
        let norm = |s: &str| s.chars().filter(|c| !c.is_whitespace() && *c != '-').flat_map(char::to_lowercase).collect::<String>();
        let (a, b) = (norm(given), norm(self.code()));
        // Constant time over the code's length.
        a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }

    fn is_closed(&self, config: &AppConfig) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return true;
        }
        if marker_path(config).exists() {
            self.closed.store(true, Ordering::Release);
            return true;
        }
        false
    }

    /// Close the page for good because users exist: a marker without an
    /// administrator, unless one is there.
    fn close_with_users(&self, config: &AppConfig) {
        self.closed.store(true, Ordering::Release);
        let marker = Marker { login: None, at: chrono::Utc::now().timestamp() };
        if let Err(e) = write_marker(config, &marker, false) {
            tracing::error!(error = %e, "First-run setup: could not write {MARKER} (closed until restart)");
        }
    }

    /// Close the page for good after it made `login`: the marker names them
    /// when `admin` (RAVE_ADMINS was empty), replacing whatever is there.
    fn close_made(&self, config: &AppConfig, login: &str, admin: bool) -> std::io::Result<()> {
        self.closed.store(true, Ordering::Release);
        match read_marker(config) {
            None => {}
            Some(Ok(Marker { login: Some(other), .. })) if other != login => tracing::error!(
                existing = %other,
                user = %login,
                "First-run setup: {MARKER} named another administrator; replacing it with the user just made"
            ),
            Some(Ok(Marker { login: None, .. })) => tracing::error!(
                user = %login,
                "First-run setup: {MARKER} was written without an administrator while the user was made; replacing it"
            ),
            Some(Ok(_)) => {}
            Some(Err(e)) => tracing::error!(error = %e, "First-run setup: {MARKER} was unreadable; replacing it"),
        }
        let marker = Marker { login: admin.then(|| login.to_string()), at: chrono::Utc::now().timestamp() };
        write_marker(config, &marker, true)
    }

    /// Print the setup code, once per process.
    fn announce(&self) {
        if self.announced.swap(true, Ordering::AcqRel) {
            return;
        }
        let code = self.code();
        // Plain lines too: the log is JSON, and this is read by people (in
        // the container log, or CasaOS / ZimaOS: the app's log).
        eprintln!(
            "\n==================== Rave first-run setup ====================\n\
             There are no users yet. Open Rave in a browser and create the\n\
             first administrator with this setup code:\n\n    {code}\n\n\
             The code changes when Rave restarts. It stops working once the\n\
             administrator exists.\n\
             ==============================================================\n"
        );
        tracing::warn!(setup_code = %code, "First-run setup: no users yet; create the first administrator in the web app with the setup code {code}");
    }

    /// Whether the page is to be shown now: possible here, not closed, and
    /// the user list empty. A list with users closes the page for good.
    /// Under the lock, so it never sees a user the page is still making;
    /// an empty list or an error is kept for [`STATUS_CACHE`].
    pub async fn needed(&self, config: &AppConfig) -> Result<bool, ChangeError> {
        if !possible(config) || self.is_closed(config) {
            return Ok(false);
        }
        let _guard = self.lock.lock().await;
        if self.is_closed(config) {
            return Ok(false);
        }
        let cached = self
            .last_check
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(at, _)| at.elapsed() < STATUS_CACHE)
            .map(|(_, r)| r.clone());
        let outcome = match cached {
            Some(r) => r.map(|()| false).map_err(ChangeError::Failed),
            None => {
                let listed = list_logins(config).await.map(|l| !l.is_empty());
                let keep = match &listed {
                    Ok(false) => Some(Ok(())),
                    Ok(true) => None,
                    Err(ChangeError::Failed(m)) => Some(Err(m.clone())),
                    Err(e) => Some(Err(format!("{e:?}"))),
                };
                *self.last_check.lock().unwrap_or_else(|e| e.into_inner()) = keep.map(|k| (Instant::now(), k));
                listed
            }
        };
        if outcome? {
            self.close_with_users(config);
            return Ok(false);
        }
        self.announce();
        Ok(true)
    }

    fn forget_check(&self) {
        *self.last_check.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The logins the user directory lists (lower case).
async fn list_logins(config: &AppConfig) -> Result<Vec<String>, ChangeError> {
    let out = admin::directory(config, serde_json::json!({ "op": "list" })).await?;
    let list: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| ChangeError::Failed(format!("unreadable list: {e}")))?;
    let users = list.get("users").and_then(|u| u.as_array()).ok_or_else(|| ChangeError::Failed("no users in the list".into()))?;
    Ok(users.iter().filter_map(|u| u.get("username")?.as_str()).map(str::to_lowercase).collect())
}

/// At start, in the background: print the code when the page is needed
/// (the user directory may take a moment to be there; asked again by the
/// page if this fails).
pub fn spawn_check(config: std::sync::Arc<AppConfig>, admin: std::sync::Arc<AdminState>) {
    if !possible(&config) || admin.first_run.is_closed(&config) {
        return;
    }
    tokio::spawn(async move {
        if let Err(e) = admin.first_run.needed(&config).await {
            tracing::warn!(error = ?e, "First-run setup: could not read the user list at start");
        }
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    needed: bool,
    password_min_length: usize,
    login_require_address: bool,
}

/// `GET /api/setup`: whether the web app shows the first-run page.
pub async fn status(Extension(config): Extension<std::sync::Arc<AppConfig>>, Extension(state): Extension<std::sync::Arc<AdminState>>) -> Response {
    let needed = match state.first_run.needed(&config).await {
        Ok(n) => n,
        Err(e) => {
            tracing::error!(error = ?e, "First-run setup: could not read the user list");
            false
        }
    };
    let body = SetupStatus {
        needed,
        password_min_length: config.password_min_length,
        login_require_address: config.login_require_address,
    };
    let mut resp = (StatusCode::OK, Json(body)).into_response();
    resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    resp
}

#[derive(Deserialize)]
pub struct SetupRequest {
    pub code: String,
    pub login: String,
    pub password: String,
}

fn closed() -> Response {
    json_error(StatusCode::GONE, codes::SETUP_CLOSED, "The first administrator exists already: sign in")
}

/// `POST /api/setup`: make the first administrator.
pub async fn create_admin(services: AppServices, Json(body): Json<SetupRequest>) -> Response {
    let config = services.config.clone();
    let first_run = &services.admin.first_run;
    if !possible(&config) {
        return json_error(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found");
    }
    if first_run.is_closed(&config) {
        return closed();
    }
    if !first_run.code_matches(&body.code) {
        tracing::warn!("First-run setup: wrong setup code");
        return json_error(StatusCode::FORBIDDEN, codes::SETUP_CODE_INVALID, "Wrong setup code: find it in Rave's log");
    }
    let login = match admin::clean_login(&body.login) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    if config.login_require_address && !login.contains('@') {
        return json_error(StatusCode::BAD_REQUEST, codes::LOGIN_NOT_ADDRESS, "The login must be a full email address");
    }
    if config.has_rave_admins() && !config.is_admin(&login) {
        return json_error(StatusCode::BAD_REQUEST, codes::SETUP_LOGIN_NOT_ADMIN, "RAVE_ADMINS does not name this login");
    }
    if let Err(msg) = password_change::validate_new_password("", &body.password, config.password_min_length) {
        return json_error(StatusCode::BAD_REQUEST, codes::INVALID_NEW_PASSWORD, &msg);
    }

    // One at a time from here: the list is read again under the lock.
    let _guard = first_run.lock.lock().await;
    first_run.forget_check();
    if first_run.is_closed(&config) {
        return closed();
    }
    match list_logins(&config).await {
        Ok(l) if l.is_empty() => {}
        Ok(_) => {
            first_run.close_with_users(&config);
            return closed();
        }
        Err(e) => return admin::directory_error(e),
    }
    let input = serde_json::json!({ "op": "add", "username": login, "password": body.password });
    if let Err(e) = admin::directory(&config, input).await {
        // A helper may fail after it wrote the user (killed at the timeout,
        // say): then the user exists, and is the one the page made.
        match list_logins(&config).await {
            Ok(l) if l == [login.clone()] => {
                tracing::warn!(error = ?e, user = %login, "First-run setup: the helper failed, but the user is in the list: made");
            }
            Ok(l) if !l.is_empty() => {
                tracing::error!(error = ?e, users = ?l, "First-run setup: the helper failed and the list has other users; closing");
                first_run.close_with_users(&config);
                return admin::directory_error(e);
            }
            _ => return admin::directory_error(e),
        }
    }
    // The user exists now: the marker before anything else. RAVE_ADMINS,
    // when set, names the administrators; the marker then names nobody.
    let admin = !config.has_rave_admins();
    if admin {
        config.first_admin.set(Some(login.clone()));
    }
    let marker_failed = first_run.close_made(&config, &login, admin).err();
    let (l, hash, now) = (login.clone(), config.user_hash(&login), chrono::Utc::now().timestamp());
    let recorded = server::with_server_db(&services.server_db, move |c| {
        server::add_user(c, &l, &hash, "first-run setup", now)?;
        server::clear_must_change(c, &l).map(|_| ())
    })
    .await;
    if let Err(e) = recorded {
        tracing::error!(error = %e, "Could not record the first administrator in the server database");
    }
    let flags = services.db_pool_manager.flags();
    flags.set_must_change(&login, false);
    flags.set_disabled(&login, false);
    admin::log_action(&services, &login, "first_admin", &login).await;
    if let Some(e) = marker_failed {
        tracing::error!(
            error = %e,
            user = %login,
            "First-run setup: the user was made, but {MARKER} could not be written. Set RAVE_ADMINS={login} \
             to keep them an administrator after a restart"
        );
        let body = serde_json::json!({
            "error": {
                "code": codes::SETUP_RECORD_FAILED,
                "message": format!(
                    "{login} was made, but Rave could not record it in DATA_DIR/{MARKER}: set RAVE_ADMINS={login} \
                     so they stay an administrator after a restart, then sign in"
                ),
                "detail": login,
                "status": 500,
            }
        });
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response();
    }
    if !admin {
        tracing::info!(user = %login, "First-run setup: the first user was made (an administrator through RAVE_ADMINS)");
    } else {
        tracing::info!(user = %login, file = MARKER, "First-run setup: the first administrator was made");
    }
    let mut resp = (StatusCode::CREATED, Json(serde_json::json!({ "login": login }))).into_response();
    resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    resp
}

/// First-run setup (`routes::registry`): the status for the sign-in page,
/// and making the first administrator: GovernorLayer -> CSRF -> handler.
pub(crate) fn routes(limits: &crate::routes::RateLimits) -> crate::routes::Routes {
    use std::time::Duration;

    use axum::middleware;
    use axum::routing::{get, post};
    use tower_governor::GovernorLayer;

    use crate::auth::csrf::csrf_protection;
    use crate::routes::Routes;

    Routes::new().route(
        "/setup",
        get(status).merge(
            post(create_admin)
                .layer::<_, std::convert::Infallible>(middleware::from_fn(csrf_protection))
                .layer::<_, std::convert::Infallible>(GovernorLayer::new(limits.config(Duration::from_secs(12), 5))),
        ),
    )
}
