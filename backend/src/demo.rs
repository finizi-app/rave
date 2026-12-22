//! `DEMO_MODE`: a public demo where anyone signs in to one shared, made-up
//! mailbox (deploy/demo). Visitors are assumed hostile, so the demo is closed
//! by default and opened route by route:
//!
//! - [`AppConfig::apply_demo_mode`](crate::config::AppConfig::apply_demo_mode)
//!   switches off every feature that reaches other servers (other accounts,
//!   OAuth, sending through other servers, the image proxy, push relays) or
//!   changes the account (password, administration, two-step verification).
//! - [`guard`] lets through only the changes the routes declare (next to
//!   each route, `routes::registry`: `.demo(method, class)`): anything else
//!   that is not a GET (uploads, imports, key and push registration, every
//!   route added later) is refused with 403 `DEMO_MODE`. Reads are open
//!   except on routes declared `.demo_hidden()` (other visitors' sessions
//!   and devices, lookups on other servers, exports as mbox). A request is
//!   judged by the route it reaches. It also caps request bodies, limits
//!   sends, new drafts, searches and other changes per client address, and
//!   lets the pages be framed by `DEMO_FRAME_ANCESTORS`.
//!   Changes are counted per client and over all clients together; text
//!   fields are capped at [`MAX_FIELD`] bytes (bodies at [`MAX_BODY_FIELD`])
//!   and the tables visitors fill at the rows their routes declare
//!   (`.demo_capped`).
//!   Refused on purpose (no `.demo` on their routes): uploads (draft
//!   attachments, contacts and calendar imports, the share target), other
//!   accounts, sending through other servers, calendar subscriptions (they
//!   fetch URLs), PGP keys, push subscriptions, two-step verification, app
//!   tokens, password change, signing other sessions out, administration,
//!   rebuilding the search index, unsubscribing (it would contact the
//!   sender's server), signing in with a password (the demo signs in
//!   through `auth/demo`), new or deleted identities (and
//!   [`identity_change_refused`] keeps the name and address of the existing
//!   ones), and the jobs that run over many messages (merge, restore as a
//!   folder, archive a folder as tags, resume, and the actions of "Select
//!   all N matching" with their undo).
//! - [`DemoSink`] stands in for SMTP: a message "sent" is delivered over LMTP
//!   to recipients in the demo login's own domain (on the demo's Dovecot) and
//!   dropped for everyone else, so no mail ever leaves. What it delivers is
//!   plain text from the demo identity, marked as a visitor's.
//! - Files (with `FILES_ENABLED`, as the demo runs): browsing and opening
//!   the seeded files, folders, rename, move, trash and restore, tags and
//!   versions; no uploads, new versions, *Save to Files* or emptying the
//!   trash. `DEMO_SEEDING` (set by `demo.sh seed` only) lets the seed upload
//!   its example files. The document editors (`OFFICE_EDITOR_URL`) open
//!   files read-only: every route that would keep what they hand back (a
//!   new version, a new document, an upload as *Save as*, a picture edit, a
//!   saved attachment or chat file) is refused here, whatever the editor or
//!   the web does. Imports (Drive, Takeout) are refused too.
//! - Notes (with `NOTES_ENABLED`, the default): the seeded notebook can be
//!   read, written, arranged (move, clone, trash and restore, tags,
//!   revisions, templates, day notes) and filled from the demo's own mail
//!   and Files. Refused: uploading attachments (new bytes), emptying the
//!   trash and importing a Trilium export.
//! - `/privacy.html` is the demo's own privacy text ([`PRIVACY_PAGE`]).
//! - Chat (feature `matrix`, against the demo's own internal homeserver):
//!   reading, and in the joined (seeded) rooms text messages, replies,
//!   threads, edits, reactions, read markers and per-room notification
//!   settings, counted as [`Class::Chat`]. Refused: uploads (pictures, voice,
//!   files, custom-emoji reactions), joining, leaving and new chats with
//!   anyone (`chat/direct`, `chat/new`, `chat/people`, `chat/address`),
//!   turning chat off, every bridge route, an
//!   external Matrix account (and `MATRIX_EXTERNAL` stops the start, see
//!   [`chat_env_problem`]), key recovery and verification, and pictures
//!   from any other homeserver.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{FromRequestParts, Request};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config::{AppConfig, DemoConfig};
use crate::smtp::client::{SendableMessage, SmtpClient, SmtpCredentials, SmtpError};

/// The error code of everything the demo refuses.
pub const DEMO_MODE: &str = "DEMO_MODE";
/// A demo rate limit or size cap.
pub const DEMO_LIMIT: &str = "DEMO_LIMIT";

/// What a change counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Class {
    /// Any other change.
    Write,
    /// A message leaves (into the sink): send, send later, invitation answers.
    Send,
    /// A draft saved (only new drafts count; the body is capped).
    Draft,
    Search,
    /// A chat message: sent, edited or forwarded.
    #[cfg_attr(not(feature = "matrix"), allow(dead_code))]
    Chat,
}

/// The most rows of a table visitors can make, all together: (table, cap).
type RowCap = (&'static str, i64);

/// What the demo makes of one route, declared with the route (see
/// `routes::registry`): the changes it allows, what each counts against and
/// how many rows it may make, and whether reads are refused too.
#[derive(Debug, Clone)]
pub(crate) struct RouteRule {
    /// The route's path as registered (`/api/tags/{id}`).
    path: String,
    changes: Vec<(Method, Class, Option<RowCap>)>,
    pub(crate) hidden: bool,
}

impl RouteRule {
    pub(crate) fn new(path: &str) -> Self {
        RouteRule { path: path.to_string(), changes: Vec::new(), hidden: false }
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// The demo allows `method`, counted against `class`, with the most
    /// rows of a table visitors can make with it (all together).
    pub(crate) fn allow(&mut self, method: Method, class: Class, cap: Option<RowCap>) {
        self.changes.push((method, class, cap));
    }

    /// Nothing of the route in the demo (a group reused somewhere the demo
    /// has no business, e.g. under administration).
    pub(crate) fn hide(&mut self) {
        self.changes.clear();
        self.hidden = true;
    }

    /// The same rule for the route nested below `prefix`.
    pub(crate) fn prefixed(mut self, prefix: &str) -> Self {
        self.path = format!("{prefix}{}", self.path);
        self
    }
}

/// One segment of a route's path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    /// `{name}`: any one segment.
    Param,
    /// `{*name}`: the rest of the path.
    Rest,
}

impl Segment {
    /// The router's preference where routes overlap: a literal before a
    /// parameter before the rest.
    fn rank(&self) -> u8 {
        match self {
            Segment::Literal(_) => 2,
            Segment::Param => 1,
            Segment::Rest => 0,
        }
    }
}

/// The demo's rules for the routes below `/api`, collected from their
/// declarations. A request is judged by the route it reaches.
#[derive(Debug, Default)]
pub(crate) struct Policy {
    routes: Vec<(Vec<Segment>, RouteRule)>,
}

impl Policy {
    /// The rules of the routes below `/api` (the others are pages: reads
    /// only). Rules for one path (several `.route` calls) are joined.
    pub(crate) fn new(rules: Vec<RouteRule>) -> Self {
        let mut routes: Vec<(Vec<Segment>, RouteRule)> = Vec::new();
        for rule in rules {
            let Some(rest) = rule.path.strip_prefix("/api/") else { continue };
            let segments: Vec<Segment> = rest
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| match s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    Some(name) if name.starts_with('*') => Segment::Rest,
                    Some(_) => Segment::Param,
                    None => Segment::Literal(s.to_string()),
                })
                .collect();
            match routes.iter_mut().find(|(s, _)| *s == segments) {
                Some((_, known)) => {
                    known.changes.extend(rule.changes);
                    known.hidden |= rule.hidden;
                }
                None => routes.push((segments, rule)),
            }
        }
        Policy { routes }
    }

    /// The route a path below `/api` reaches, as the router picks it: of
    /// the routes that fit, the one with a literal where the others have a
    /// parameter, from the left.
    fn route(&self, path: &[&str]) -> Option<&RouteRule> {
        let fits = |segments: &[Segment]| {
            let mut i = 0;
            for s in segments {
                match s {
                    Segment::Rest => return i < path.len(),
                    Segment::Param if i < path.len() => {}
                    Segment::Literal(l) if path.get(i) == Some(&l.as_str()) => {}
                    _ => return false,
                }
                i += 1;
            }
            i == path.len()
        };
        self.routes
            .iter()
            .filter(|(segments, _)| fits(segments))
            .max_by(|(a, _), (b, _)| a.iter().map(Segment::rank).cmp(b.iter().map(Segment::rank)))
            .map(|(_, rule)| rule)
    }

    fn change(&self, method: &Method, path: &[&str]) -> Option<(Class, Option<RowCap>)> {
        self.route(path)?.changes.iter().find(|(m, _, _)| m == method).map(|(_, class, cap)| (*class, *cap))
    }

    /// What a change below `/api` counts against; `None`: refused.
    fn write_class(&self, method: &Method, path: &[&str]) -> Option<Class> {
        self.change(method, path).map(|(class, _)| class)
    }

    /// Whether a read below `/api` is refused.
    fn read_refused(&self, path: &[&str]) -> bool {
        self.route(path).is_some_and(|rule| rule.hidden)
    }

    /// The row cap for a change that adds a row: (table, cap).
    fn row_cap(&self, method: &Method, path: &[&str]) -> Option<RowCap> {
        self.change(method, path).and_then(|(_, cap)| cap)
    }
}

/// Largest upload `demo.sh seed` sends while `DEMO_SEEDING` lets it fill
/// Files (one generated example file a request).
const SEED_UPLOAD_MAX: usize = 16 * 1024 * 1024;

/// Longest text value in a change (JSON string), in bytes, except
/// [`BODY_FIELDS`].
const MAX_FIELD: usize = 1024;
/// Longest body-like text value (a template, signature, description, ...).
const MAX_BODY_FIELD: usize = 8 * 1024;
/// JSON keys whose values are bodies (see [`MAX_BODY_FIELD`]).
const BODY_FIELDS: &[&str] = &[
    "body", "body_html", "bodyHtml", "html", "text", "signature_html", "signatureHtml", "description", "notes", "attendees",
    // A chat message's HTML (its `body` is the plain text).
    "formatted",
];

/// Shared state of [`guard`]: the settings and the rate counters.
pub struct DemoState {
    config: DemoConfig,
    frame_ancestors: Option<HeaderValue>,
    limiter: Limiter,
    /// The demo login's data directory name (its database).
    user_hash: String,
    /// The demo homeserver's name (`MATRIX_SERVER_NAME`): chat pictures come
    /// from it only.
    chat_server: Option<String>,
    /// What the routes allow (their declarations).
    policy: Policy,
}

impl DemoState {
    /// `None` outside DEMO_MODE. `policy`: the routes' declarations.
    pub(crate) fn new(config: &AppConfig, policy: Policy) -> Option<Arc<Self>> {
        if !config.demo.mode {
            return None;
        }
        let list = frame_ancestors(&config.demo.frame_ancestors).unwrap_or_default();
        let frame_ancestors = (!list.is_empty())
            .then(|| HeaderValue::from_str(&format!("frame-ancestors 'self' {}", list.join(" "))).ok())
            .flatten();
        let user_hash = config.user_hash(config.demo.user.as_deref().unwrap_or_default());
        let chat_server = std::env::var("MATRIX_SERVER_NAME").ok().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        Some(Arc::new(Self { config: config.demo.clone(), frame_ancestors, limiter: Limiter::default(), user_hash, chat_server, policy }))
    }

    /// The CSP directive for the pages: `'self'` and DEMO_FRAME_ANCESTORS.
    pub fn frame_ancestors_directive(&self) -> Option<&str> {
        self.frame_ancestors.as_ref().and_then(|v| v.to_str().ok())
    }
}

/// DEMO_FRAME_ANCESTORS as CSP sources: `https://host[:port]` (or
/// `http://localhost[:port]`, for trying it), separated by spaces or commas.
pub fn frame_ancestors(raw: &str) -> Result<Vec<String>, String> {
    raw.split([' ', ',']).filter(|s| !s.is_empty()).map(|origin| {
        let bad = || format!("DEMO_FRAME_ANCESTORS: `{origin}` is not an origin like https://docs.example.com");
        let (scheme, rest) = origin.split_once("://").ok_or_else(bad)?;
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
            _ => (rest, None),
        };
        let host_ok = !host.is_empty()
            && host.len() <= 253
            && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            && !host.starts_with(['.', '-']);
        let local = matches!(host, "localhost" | "127.0.0.1");
        if !host_ok || !(scheme == "https" || (scheme == "http" && local)) {
            return Err(bad());
        }
        Ok(match port {
            Some(p) => format!("{scheme}://{host}:{p}"),
            None => format!("{scheme}://{host}"),
        })
    }).collect()
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({ "error": { "code": code, "message": message, "status": status.as_u16() } });
    (status, [(header::CONTENT_TYPE, "application/json")], body.to_string()).into_response()
}

fn refused() -> Response {
    refuse(StatusCode::FORBIDDEN, DEMO_MODE, "Not available in the demo")
}

/// Whether `path` (segments) matches `pattern` (`*` is one segment).
fn matches(pattern: &str, path: &[&str]) -> bool {
    let p: Vec<&str> = pattern.split('/').collect();
    p.len() == path.len() && p.iter().zip(path).all(|(a, b)| *a == "*" || a == b)
}

/// The demo's rule for a request (method, path segments below the app),
/// as the route-table test (`routes/tests/route_table.rs`) records it:
/// `read`, `refused`, or the class a change counts against (and its row cap).
#[cfg(test)]
pub(crate) fn describe(policy: &Policy, method: &Method, segments: &[&str]) -> String {
    let read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if segments.first() == Some(&"share-target") {
        return "refused".into();
    }
    if segments.first() != Some(&"api") {
        return if read { "read" } else { "refused" }.into();
    }
    let path = &segments[1..];
    if read {
        return if policy.read_refused(path) { "refused" } else { "read" }.into();
    }
    let Some(class) = policy.write_class(method, path) else { return "refused".into() };
    let class = format!("{class:?}").to_ascii_lowercase();
    match policy.row_cap(method, path) {
        Some((table, cap)) => format!("{class} cap {table} {cap}"),
        None => class,
    }
}

/// Whether a JSON body has a text value over its cap ([`MAX_FIELD`], or
/// [`MAX_BODY_FIELD`] for [`BODY_FIELDS`]). Returns the offending key.
fn oversized_field(value: &serde_json::Value) -> Option<String> {
    fn walk(v: &serde_json::Value, key: &str) -> Option<String> {
        match v {
            serde_json::Value::String(s) => {
                let cap = if BODY_FIELDS.contains(&key) { MAX_BODY_FIELD } else { MAX_FIELD };
                (s.len() > cap).then(|| key.to_string())
            }
            serde_json::Value::Array(a) => a.iter().find_map(|x| walk(x, key)),
            serde_json::Value::Object(o) => o.iter().find_map(|(k, x)| walk(x, k)),
            _ => None,
        }
    }
    walk(value, "")
}

/// Longest reaction key in the demo, in bytes: an emoji sequence or a short
/// text, never a custom emoji (an `mxc://` picture).
const MAX_REACTION_KEY: usize = 64;

/// Checks on a chat change's body. `Some(response)`: refused. Reactions are
/// emoji or short text only: a custom emoji is a picture (`mxc://`), which
/// may live on another homeserver and would be an upload by other means.
fn chat_change_refused(method: &Method, path: &[&str], body: Option<&serde_json::Value>) -> Option<Response> {
    if *method == Method::POST && matches("chat/rooms/*/events/*/reactions", path) {
        let key = body.and_then(|b| b.get("key")).and_then(|k| k.as_str()).unwrap_or_default();
        if key.trim_start().to_ascii_lowercase().starts_with("mxc:") {
            return Some(refused());
        }
        if key.len() > MAX_REACTION_KEY {
            return Some(refuse(StatusCode::PAYLOAD_TOO_LARGE, DEMO_LIMIT, "Too long for the demo"));
        }
    }
    None
}

/// Whether a read of a chat picture is refused: `GET chat/avatar?mxc=` only
/// for pictures on the demo's own homeserver (`server`), so nothing makes
/// the homeserver (or Rave) fetch from another one. Without a homeserver
/// name every picture is refused.
fn chat_avatar_refused(path: &[&str], query: Option<&str>, server: Option<&str>) -> bool {
    if path != ["chat", "avatar"] {
        return false;
    }
    let Some(server) = server else { return true };
    let mxc = query
        .into_iter()
        .flat_map(|q| url::form_urlencoded::parse(q.as_bytes()))
        .filter(|(k, _)| k == "mxc")
        .map(|(_, v)| v.into_owned())
        .collect::<Vec<_>>();
    let [mxc] = &mxc[..] else { return true };
    let host = mxc.strip_prefix("mxc://").and_then(|rest| rest.split_once('/')).map(|(host, _)| host.to_ascii_lowercase());
    host.as_deref() != Some(server)
}

/// Chat settings that DEMO_MODE cannot run with: an external Matrix account
/// (`MATRIX_EXTERNAL`) signs in to other homeservers, and
/// `MATRIX_ALLOWED_PRIVATE_HOSTS` opens addresses for it. `env` looks up a
/// variable. `Some(message)`: the server must not start.
pub fn chat_env_problem(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |k: &str| env(k).map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty());
    if set("MATRIX_EXTERNAL").is_some_and(|v| matches!(v.as_str(), "on" | "true" | "yes" | "1")) {
        return Some("DEMO_MODE cannot run with MATRIX_EXTERNAL on (external Matrix accounts reach other servers)".into());
    }
    if set("MATRIX_ALLOWED_PRIVATE_HOSTS").is_some() {
        return Some("DEMO_MODE cannot run with MATRIX_ALLOWED_PRIVATE_HOSTS".into());
    }
    if let Some(mode) = set("MATRIX_MODE")
        && mode != "internal"
    {
        return Some(format!("DEMO_MODE runs chat only with MATRIX_MODE=internal, not `{mode}`"));
    }
    None
}

/// A path segment as the router's `Path` extractor reads it: `%XX`
/// decoded (no `+` for a space). `None` when it is not valid percent
/// encoding or UTF-8.
fn percent_decoded(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Whether a change to the identity in the path segment `id` is refused:
/// it would change its display name or address (visitors may change its
/// signature and Reply-To only: the name and address are on every message
/// the demo delivers). The segment is read as the handler reads it
/// (percent-decoded), and anything that cannot be checked (an id that does
/// not parse, no such identity, a database error) is refused too.
fn identity_change_refused(conn: &rusqlite::Connection, id: &str, body: &serde_json::Value) -> bool {
    let Some(id) = percent_decoded(id).and_then(|id| id.parse::<i64>().ok()) else { return true };
    let Ok(Some(current)) = crate::db::identities::get_identity(conn, id) else { return true };
    let differs = |key: &str, now: &str| body.get(key).and_then(|v| v.as_str()).is_some_and(|v| v.trim() != now.trim());
    differs("display_name", &current.display_name) || differs("email", &current.email)
}

/// Checks that need the demo account's database: the row caps and identity
/// changes. `Some(response)`: refused. An identity change that cannot be
/// checked (no database) is refused.
async fn database_checks(
    state: &DemoState,
    parts: &axum::http::request::Parts,
    path: &[&str],
    body: Option<&serde_json::Value>,
) -> Option<Response> {
    let cap = state.policy.row_cap(&parts.method, path);
    let identity = (parts.method == Method::PUT && path.len() == 2 && path[0] == "identities").then(|| path[1].to_string());
    if cap.is_none() && identity.is_none() {
        return None;
    }
    let identity_refused = || Some(refuse(StatusCode::FORBIDDEN, DEMO_MODE, "The demo identity's name and address cannot be changed"));
    let checks_identity = identity.is_some();
    let Some(pool) = parts.extensions.get::<Arc<crate::db::pool::DbPoolManager>>().cloned() else {
        return if checks_identity { identity_refused() } else { None };
    };
    let body = body.cloned().unwrap_or(serde_json::Value::Null);
    let verdict = crate::db::pool::with_user_db(&pool, &state.user_hash, move |conn| {
        if let Some((table, cap)) = cap {
            // `table` is a constant from a route's declaration.
            let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap_or(0);
            if n >= cap {
                return Ok(Some(refuse(StatusCode::FORBIDDEN, DEMO_LIMIT, &format!("The demo keeps at most {cap} of these; delete some first"))));
            }
        }
        if let Some(id) = identity
            && identity_change_refused(conn, &id, &body)
        {
            return Ok(Some(refuse(StatusCode::FORBIDDEN, DEMO_MODE, "The demo identity's name and address cannot be changed")));
        }
        Ok(None)
    })
    .await;
    match verdict {
        Ok(v) => v,
        Err(e) if checks_identity => {
            tracing::warn!(error = %e, "Demo: could not check an identity change; refused");
            identity_refused()
        }
        Err(_) => None,
    }
}

/// The demo's privacy text, served at `/privacy.html` in DEMO_MODE.
pub const PRIVACY_PAGE: &str = include_str!("demo_privacy.html");

fn privacy_page(state: &DemoState) -> Response {
    let frame = state.frame_ancestors_directive().unwrap_or("frame-ancestors 'self'");
    let csp = format!("default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; {frame}");
    let mut resp = (StatusCode::OK, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], PRIVACY_PAGE).into_response();
    if let Ok(v) = HeaderValue::from_str(&csp) {
        resp.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
    }
    resp
}

/// Middleware for the whole app in DEMO_MODE (see the module comment).
pub async fn guard(state: Arc<DemoState>, req: Request, next: Next) -> Response {
    let raw_path = req.uri().path().to_string();
    let segments: Vec<&str> = raw_path.split('/').filter(|s| !s.is_empty()).collect();
    let api = segments.first() == Some(&"api");
    let read = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);

    // The Android share sheet posts files; there is nothing else outside /api to refuse.
    if segments.first() == Some(&"share-target") {
        return refused();
    }
    if read && segments == ["privacy.html"] {
        return privacy_page(&state);
    }

    let mut req = req;
    if api {
        let path = &segments[1..];
        if read {
            if state.policy.read_refused(path) || chat_avatar_refused(path, req.uri().query(), state.chat_server.as_deref()) {
                return refused();
            }
        } else {
            // `demo.sh seed` uploads the example files (DEMO_SEEDING).
            let seed_upload = state.config.seeding && *req.method() == Method::POST && path == ["files"];
            let Some(class) = state.policy.write_class(req.method(), path).or(seed_upload.then_some(Class::Write)) else {
                return refused();
            };
            let (mut parts, body) = req.into_parts();
            let crate::routes::ClientIp(ip) = crate::routes::ClientIp::from_request_parts(&mut parts, &()).await.unwrap_or_else(|e| match e {});

            // The body, read up to the cap (also without a Content-Length).
            let cap = if seed_upload {
                SEED_UPLOAD_MAX
            } else if matches!(class, Class::Send | Class::Draft) {
                state.config.max_message_kb.min(state.config.max_body_kb) as usize * 1024
            } else {
                state.config.max_body_kb as usize * 1024
            };
            let bytes = match axum::body::to_bytes(body, cap).await {
                Ok(b) => b,
                Err(_) => return refuse(StatusCode::PAYLOAD_TOO_LARGE, DEMO_LIMIT, "Too large for the demo"),
            };

            // Text fields of ordinary changes are short (bodies a little longer).
            let json: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
            if matches!(class, Class::Write | Class::Chat)
                && let Some(key) = json.as_ref().and_then(oversized_field)
            {
                tracing::debug!(%key, "Demo: field too long");
                return refuse(StatusCode::PAYLOAD_TOO_LARGE, DEMO_LIMIT, "Too long for the demo");
            }

            if let Some(resp) = chat_change_refused(&parts.method, path, json.as_ref()) {
                return resp;
            }

            let draft = (class == Class::Draft && path.len() == 2).then(|| path[1].to_string());
            if let Err(retry) = state.limiter.check(&state.config, ip, class, draft, Instant::now()) {
                let mut resp = refuse(StatusCode::TOO_MANY_REQUESTS, DEMO_LIMIT, "Demo limit reached; try again later");
                if let Ok(v) = HeaderValue::from_str(&retry.as_secs().max(1).to_string()) {
                    resp.headers_mut().insert(header::RETRY_AFTER, v);
                }
                return resp;
            }
            if let Some(resp) = database_checks(&state, &parts, path, json.as_ref()).await {
                return resp;
            }
            req = Request::from_parts(parts, Body::from(bytes));
        }
    } else if !read {
        return refused();
    }

    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();

    // Framing: only by DEMO_FRAME_ANCESTORS (the page CSP has them, see
    // csp.rs); a page without a CSP still gets the directive.
    if !api {
        headers.remove(header::X_FRAME_OPTIONS);
        if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
            let v = state.frame_ancestors.clone().unwrap_or(HeaderValue::from_static("frame-ancestors 'self'"));
            headers.insert(header::CONTENT_SECURITY_POLICY, v);
        }
    }

    // Cookies for a frame on another site (DEMO_COOKIE_SAMESITE).
    let samesite = state.config.cookie_samesite.trim().to_ascii_lowercase();
    if samesite != "strict" {
        let cookies: Vec<HeaderValue> = headers.get_all(header::SET_COOKIE).iter().cloned().collect();
        if !cookies.is_empty() {
            headers.remove(header::SET_COOKIE);
            for c in cookies {
                let rewritten = c.to_str().map(|s| rewrite_cookie(s, &samesite)).ok().and_then(|s| HeaderValue::from_str(&s).ok());
                headers.append(header::SET_COOKIE, rewritten.unwrap_or(c));
            }
        }
    }
    resp
}

/// A Set-Cookie value with `SameSite=Lax`, or `SameSite=None; Secure;
/// Partitioned` (CHIPS: kept per top-level site, so browsers that block
/// third-party cookies still keep it for the framing page).
fn rewrite_cookie(cookie: &str, samesite: &str) -> String {
    let attrs: Vec<&str> = cookie
        .split(';')
        .map(str::trim)
        .filter(|a| {
            let l = a.to_ascii_lowercase();
            !l.starts_with("samesite") && l != "secure" && l != "partitioned"
        })
        .collect();
    let mut out = attrs.join("; ");
    match samesite {
        "none" => out.push_str("; Secure; SameSite=None; Partitioned"),
        _ => {
            if cookie.to_ascii_lowercase().split(';').any(|a| a.trim() == "secure") {
                out.push_str("; Secure");
            }
            out.push_str("; SameSite=Lax");
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Rate limits
// ---------------------------------------------------------------------------

/// Most client keys counted at once. Past it, new clients share one
/// overflow count until a prune (at most every [`PRUNE_EVERY`]) makes room,
/// so a flood of addresses neither grows the table nor locks everyone out.
const MAX_KEYS: usize = 50_000;
const PRUNE_EVERY: Duration = Duration::from_secs(60);

/// Who a count is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Who {
    /// An IPv4 address or an IPv6 /56.
    Client(IpAddr),
    /// New clients while the table is full.
    Overflow,
    /// Every client together.
    All,
}

/// Times of the counted changes (and the draft ids) per client and class.
type Window = VecDeque<(Instant, Option<String>)>;

#[derive(Default)]
struct Windows {
    map: HashMap<(Who, Class), Window>,
    last_prune: Option<Instant>,
}

/// Sliding-window counters per client and over all clients.
#[derive(Default)]
struct Limiter {
    inner: Mutex<Windows>,
}

/// The key of a client: an IPv4 address, or the /56 of an IPv6 address (a
/// home or small site gets a /56 or a /48; per /64 one connection could
/// count as 256 clients).
fn client_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3] & 0xff00, 0, 0, 0, 0))
        }
    }
}

/// Drop what fell out of the window; `Err(time to wait)` when `limit` is
/// reached. A draft already counted in the window is free (`Ok(false)`).
fn room(q: &mut Window, window: Duration, limit: usize, draft: Option<&String>, now: Instant) -> Result<bool, Duration> {
    while q.front().is_some_and(|(t, _)| now.duration_since(*t) >= window) {
        q.pop_front();
    }
    if let Some(id) = draft
        && q.iter().any(|(_, d)| d.as_ref() == Some(id))
    {
        return Ok(false);
    }
    if q.len() >= limit {
        let oldest = q.front().map(|(t, _)| *t).unwrap_or(now);
        return Err(window.saturating_sub(now.duration_since(oldest)).max(Duration::from_secs(1)));
    }
    Ok(true)
}

impl Limiter {
    /// Count one change for the client and for everyone, or `Err(time to
    /// wait)` when either is at its limit. A draft counts only the first time
    /// its id is seen in the window (autosave saves it again and again).
    fn check(&self, cfg: &DemoConfig, ip: IpAddr, class: Class, draft: Option<String>, now: Instant) -> Result<(), Duration> {
        let (limit, window) = match class {
            Class::Write => (cfg.writes_per_minute, Duration::from_secs(60)),
            Class::Send => (cfg.sends_per_hour, Duration::from_secs(3600)),
            Class::Draft => (cfg.drafts_per_hour, Duration::from_secs(3600)),
            Class::Search => (cfg.searches_per_minute, Duration::from_secs(60)),
            Class::Chat => (cfg.chat_sends_per_hour, Duration::from_secs(3600)),
        };
        let limit = limit as usize;
        let global = limit.saturating_mul(cfg.global_factor.max(1) as usize);
        let mut w = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        let mut who = Who::Client(client_key(ip));
        if !w.map.contains_key(&(who, class)) && w.map.len() >= MAX_KEYS {
            if w.last_prune.is_none_or(|t| now.duration_since(t) >= PRUNE_EVERY) {
                w.last_prune = Some(now);
                w.map.retain(|(k, _), q| {
                    !matches!(k, Who::Client(_)) || q.back().is_some_and(|(t, _)| now.duration_since(*t) < Duration::from_secs(3600))
                });
            }
            if w.map.len() >= MAX_KEYS {
                who = Who::Overflow;
            }
        }
        let own_limit = if who == Who::Overflow { global } else { limit };

        let mine = w.map.entry((who, class)).or_default();
        if !room(mine, window, own_limit, draft.as_ref(), now)? {
            return Ok(());
        }
        let all = w.map.entry((Who::All, class)).or_default();
        room(all, window, global, None, now)?;
        all.push_back((now, None));
        w.map.entry((who, class)).or_default().push_back((now, draft));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Sign-in
// ---------------------------------------------------------------------------

/// Body of `POST /api/auth/demo`.
#[derive(serde::Deserialize, Default)]
pub struct DemoLoginRequest {
    pub browser_id: Option<String>,
}

/// `POST /api/auth/demo`: sign in to the shared demo account (DEMO_USER)
/// without typing. 404 outside DEMO_MODE.
pub async fn demo_login(
    services: crate::routes::AppServices,
    client: crate::routes::sessions::Client,
    secure: crate::routes::SecureCookies,
    headers: axum::http::HeaderMap,
    body: Option<axum::Json<DemoLoginRequest>>,
) -> Response {
    let demo = &services.config.demo;
    let (true, Some(user), Some(password)) = (demo.mode, demo.user.clone(), demo.password.clone()) else {
        return refuse(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found");
    };
    // Only a browser this server knows (one of ours, still here); any other
    // id gets a new browser, as without one. The HttpOnly cookie is preferred;
    // the body field stays for internal/old callers.
    let browser_id = crate::routes::auth::extract_browser_id(&headers)
        .filter(|id| services.store.browser_exists(id))
        .or_else(|| {
            body.and_then(|b| b.0.browser_id)
                .filter(|id| crate::auth::session::SessionStore::valid_browser_id(id) && services.store.browser_exists(id))
        });
    // Sign-ins need no password here: keep the number of sessions bounded.
    let trimmed = services.store.trim_to(demo.max_sessions.saturating_sub(1));
    if trimmed > 0 {
        tracing::info!(trimmed, "Demo: signed out the least recently used sessions");
    }
    let request = crate::routes::auth::LoginRequest {
        email: user,
        password,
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
    crate::routes::auth::login_with_browser(services, client, secure, None, request).await
}

// ---------------------------------------------------------------------------
// Example connected accounts
// ---------------------------------------------------------------------------

/// An example connected account of the demo login (`DEMO_ACCOUNTS`): its
/// mail is in the seed mailbox, addressed to it, so the inbox shows it as
/// its own entry. It is stored switched off with no password and is never
/// fetched (other accounts are off in DEMO_MODE, see
/// [`AppConfig::apply_demo_mode`](crate::config::AppConfig::apply_demo_mode)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemoAccount {
    pub name: String,
    pub address: String,
    /// "password", "google" or "microsoft" (the icon it is shown with).
    pub auth: String,
    pub host: String,
}

impl DemoAccount {
    /// `name|address|auth|host` entries separated by `;` (blank: none).
    pub fn parse_list(raw: &str) -> Result<Vec<DemoAccount>, String> {
        raw.split(';')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(|entry| {
                let fields: Vec<&str> = entry.split('|').map(str::trim).collect();
                let [name, address, auth, host] = fields[..] else {
                    return Err(format!("DEMO_ACCOUNTS: `{entry}` is not name|address|auth|host"));
                };
                let plain = |s: &str| !s.is_empty() && s.len() <= 200 && !s.chars().any(|c| c.is_control());
                if !plain(name) || !plain(host) || address.parse::<lettre::Address>().is_err() {
                    return Err(format!("DEMO_ACCOUNTS: `{entry}` needs a name, an address and a host"));
                }
                if !matches!(auth, "password" | "google" | "microsoft") {
                    return Err(format!("DEMO_ACCOUNTS: auth must be password, google or microsoft, not `{auth}`"));
                }
                Ok(DemoAccount { name: name.into(), address: address.into(), auth: auth.into(), host: host.into() })
            })
            .collect()
    }
}

/// The demo login's first sign-in: add the example accounts, each with an
/// identity of its address named `display_name`. Nothing when the login has
/// connected accounts already. Returns how many were added.
pub fn add_example_accounts(
    conn: &rusqlite::Connection,
    accounts: &[DemoAccount],
    local_login: &str,
    display_name: &str,
    now: i64,
) -> Result<usize, String> {
    use crate::db::fetch_accounts::{insert_account, list_accounts, AccountFields};
    if accounts.is_empty() || !list_accounts(conn)?.is_empty() {
        return Ok(0);
    }
    let tx = crate::db::write_tx(conn).map_err(|e| format!("Failed to add the demo accounts: {e}"))?;
    for a in accounts {
        let fields = AccountFields {
            name: a.name.clone(),
            host: a.host.clone(),
            port: 993,
            security: "tls".into(),
            username: a.address.clone(),
            auth: a.auth.clone(),
            fetch_spam: false,
            // Never fetched: off here too, whatever the server's settings.
            enabled: false,
            apply_filters: false,
            cleanup_days: None,
            backfill_days: None,
            local_login: local_login.into(),
            deliver_folder: None,
            mirror_deletes: None,
        };
        let id = insert_account(&tx, &fields, &[], now)?;
        crate::db::identities::ensure_account_identity(&tx, id, &a.address, display_name)?;
    }
    // Inbox mail already cached is classified again (the sync worker's backfill).
    let names: Vec<&str> = accounts.iter().map(|a| a.name.as_str()).collect();
    crate::fetch::source::reclassify(&tx, &names)?;
    tx.commit().map_err(|e| format!("Failed to add the demo accounts: {e}"))?;
    Ok(accounts.len())
}

// ---------------------------------------------------------------------------
// Outgoing mail
// ---------------------------------------------------------------------------

/// Most local deliveries for one message.
const MAX_LOCAL_RECIPIENTS: usize = 5;

/// Subject prefix of what visitors send into the shared mailbox.
const VISITOR_SUBJECT: &str = "[Demo visitor] ";

/// The demo's "SMTP server": delivers over LMTP (LMTP_HOST) to recipients in
/// the demo login's domain and drops everything else. It opens no other
/// connection, whatever the message or the credentials say. What it delivers
/// is rewritten ([`DemoSink::visitor_copy`]): it lands in a mailbox every
/// visitor reads.
pub struct DemoSink {
    lmtp: Option<(String, u16)>,
    local_domain: String,
    /// `DEMO_NAME <DEMO_USER>`.
    from: String,
}

impl DemoSink {
    pub fn new(config: &AppConfig) -> Self {
        let local_domain = config
            .demo
            .user
            .as_deref()
            .and_then(|u| u.rsplit_once('@'))
            .map(|(_, d)| d.to_ascii_lowercase())
            .unwrap_or_default();
        let user = config.demo.user.clone().unwrap_or_default();
        let name = config.demo.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
        let from = match (name, user.parse::<lettre::Address>()) {
            (Some(name), Ok(addr)) => lettre::message::Mailbox::new(Some(name.to_string()), addr).to_string(),
            _ => user,
        };
        Self { lmtp: config.lmtp_host.clone().map(|h| (h, config.lmtp_port)), local_domain, from }
    }

    /// The message as it is delivered into the shared mailbox: from the demo
    /// identity whatever the visitor chose, the subject marked, plain text
    /// only (no HTML, so no remote or `data:` images, no styling), without
    /// attachments.
    fn visitor_copy(&self, message: &SendableMessage) -> SendableMessage {
        let text = if message.text_body.trim().is_empty() {
            message.html_body.as_deref().map(crate::snippet::html_to_text).unwrap_or_default()
        } else {
            message.text_body.clone()
        };
        let subject = message.subject.strip_prefix(VISITOR_SUBJECT).unwrap_or(&message.subject);
        SendableMessage {
            from: self.from.clone(),
            subject: format!("{VISITOR_SUBJECT}{subject}"),
            text_body: text,
            html_body: None,
            attachments: vec![],
            reply_to: None,
            pgp: None,
            ..message.clone()
        }
    }

    /// The bare addresses of the recipients that stay here.
    fn local_recipients(&self, message: &SendableMessage) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for raw in message.to.iter().chain(&message.cc).chain(&message.bcc) {
            let Ok(mb) = raw.parse::<lettre::message::Mailbox>() else { continue };
            let addr = mb.email.to_string().to_ascii_lowercase();
            if !self.local_domain.is_empty() && mb.email.domain().eq_ignore_ascii_case(&self.local_domain) && !out.contains(&addr) {
                out.push(addr);
            }
        }
        out.truncate(MAX_LOCAL_RECIPIENTS);
        out
    }
}

#[async_trait::async_trait]
impl SmtpClient for DemoSink {
    async fn send_message(&self, _creds: &SmtpCredentials, message: &SendableMessage) -> Result<String, SmtpError> {
        let from: lettre::message::Mailbox = message.from.parse().map_err(|_| SmtpError::InvalidAddress(message.from.clone()))?;
        for addr in message.to.iter().chain(&message.cc).chain(&message.bcc) {
            addr.parse::<lettre::message::Mailbox>().map_err(|_| SmtpError::InvalidAddress(addr.clone()))?;
        }
        let message_id = format!("<{}.demo@{}>", uuid::Uuid::new_v4(), from.email.domain());
        let local = self.local_recipients(message);
        if let Some((host, port)) = &self.lmtp
            && !local.is_empty()
        {
            let copy = self.visitor_copy(message);
            let bytes = crate::routes::send::build_rfc822_bytes(&copy, &message_id).map_err(SmtpError::SendFailed)?;
            let sender = copy.from.parse::<lettre::message::Mailbox>().map(|m| m.email.to_string()).unwrap_or_else(|_| from.email.to_string());
            for rcpt in &local {
                match crate::fetch::lmtp::deliver(host, *port, &sender, rcpt, &bytes).await {
                    Ok(outcome) => tracing::info!(?outcome, "Demo: delivered locally"),
                    Err(e) => tracing::warn!(error = %e, "Demo: local delivery failed"),
                }
            }
        }
        let dropped = message.to.len() + message.cc.len() + message.bcc.len() - local.len();
        tracing::info!(local = local.len(), dropped, "Demo: message sent into the sink");
        Ok(message_id)
    }

    async fn test_login(&self, _creds: &SmtpCredentials) -> Result<(), SmtpError> {
        Err(SmtpError::SendFailed("Not available in the demo".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DemoConfig {
        DemoConfig { mode: true, ..Default::default() }
    }

    /// What the routes declare (`routes::registry`).
    fn policy() -> Policy {
        Policy::new(crate::routes::route_rules(&AppConfig::test_defaults()))
    }

    fn seg(p: &str) -> Vec<&str> {
        p.split('/').filter(|s| !s.is_empty()).collect()
    }

    #[test]
    fn identity_ids_are_percent_decoded_and_unknown_ones_refused() {
        assert_eq!(percent_decoded("%31%32").as_deref(), Some("12"));
        assert_eq!(percent_decoded("7").as_deref(), Some("7"));
        assert_eq!(percent_decoded("a+b").as_deref(), Some("a+b"));
        assert!(percent_decoded("%ZZ").is_none());
        assert!(percent_decoded("%3").is_none());
        assert!(percent_decoded("%FF").is_none(), "not UTF-8");
        let conn = crate::db::pool::open_test_db();
        let id = crate::db::identities::create_identity(
            &conn,
            &crate::db::identities::CreateIdentity { display_name: "Alice".into(), email: "alice@example.com".into(), signature_html: String::new(), is_default: true },
        )
        .unwrap()
        .id;
        let change = serde_json::json!({"email": "bob@example.com"});
        let same = serde_json::json!({"email": "alice@example.com"});
        let encoded: String = id.to_string().bytes().map(|b| format!("%{b:02X}")).collect();
        assert!(identity_change_refused(&conn, &encoded, &change), "an encoded id is the same identity");
        assert!(!identity_change_refused(&conn, &encoded, &same));
        assert!(identity_change_refused(&conn, &(id + 1000).to_string(), &same), "no such identity: refused");
        assert!(identity_change_refused(&conn, "one", &same), "not an id: refused");
        assert!(identity_change_refused(&conn, "%ZZ", &same));
        let broken = rusqlite::Connection::open_in_memory().unwrap();
        assert!(identity_change_refused(&broken, &id.to_string(), &same), "a database error: refused");
    }

    #[test]
    fn example_accounts_are_parsed_strictly() {
        let list = DemoAccount::parse_list(" Gmail|a.b@gmail.example|google|imap.gmail.example ;Lumen & Pine | a@lumenpine.example | password | imap.lumenpine.example;").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1], DemoAccount { name: "Lumen & Pine".into(), address: "a@lumenpine.example".into(), auth: "password".into(), host: "imap.lumenpine.example".into() });
        assert!(DemoAccount::parse_list("").unwrap().is_empty());
        for bad in ["Gmail|a@b.example|google", "Gmail|not-an-address|google|h.example", "Gmail|a@b.example|oauth|h.example", "|a@b.example|password|h.example"] {
            assert!(DemoAccount::parse_list(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn example_accounts_are_added_once_switched_off_with_their_identities() {
        let conn = crate::db::pool::open_test_db();
        let list = DemoAccount::parse_list("Work|alex@work.example|password|imap.work.example").unwrap();
        // Inbox mail already cached as direct mail becomes unknown, to be classified again.
        crate::db::folders::upsert_folder(&conn, crate::db::folders::UpsertFolderParams { name: "INBOX", delimiter: Some("/"), parent: None, flags_csv: "", is_subscribed: true, total_count: 0, unread_count: 0, uid_validity: 1, highest_modseq: 0 }).unwrap();
        conn.execute("INSERT INTO messages (folder, uid, subject, date, fetched_from) VALUES ('INBOX', 1, 's', '', '')", []).unwrap();
        assert_eq!(add_example_accounts(&conn, &list, "alex@example.com", "Alex Morgan", 5).unwrap(), 1);
        assert_eq!(add_example_accounts(&conn, &list, "alex@example.com", "Alex Morgan", 6).unwrap(), 0, "only when there are none");
        let accounts = crate::db::fetch_accounts::list_accounts(&conn).unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(!accounts[0].enabled && accounts[0].password_enc.is_empty() && accounts[0].delivers_into("INBOX"));
        assert!(!crate::db::fetch_accounts::has_enabled(&conn), "the fetcher would leave it alone even if it ran");
        let identity: (String, Option<i64>) = conn
            .query_row("SELECT display_name, account_id FROM identities WHERE email = 'alex@work.example'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(identity, ("Alex Morgan".to_string(), Some(accounts[0].id)));
        let source: Option<String> = conn.query_row("SELECT fetched_from FROM messages WHERE uid = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(source, None);
    }

    #[test]
    fn only_listed_changes_are_allowed() {
        assert_eq!(policy().write_class(&Method::POST, &seg("messages/send")), Some(Class::Send));
        assert_eq!(policy().write_class(&Method::POST, &seg("drafts/abc")), Some(Class::Draft));
        assert_eq!(policy().write_class(&Method::POST, &seg("drafts/abc/attachments")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("contacts/import")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("contacts/merge")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("contacts/merges/12/undo")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("contacts/chat-suggestions/link")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("contacts/chat-links/3/undo")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PUT, &seg("identities/3/smtp")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("identities/smtp/test")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("auth/sessions/sign-out-others")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("something/new")), None);
        assert!(policy().read_refused(&seg("auth/sessions")));
        assert!(policy().read_refused(&seg("mfa/second-factor/keys")));
        assert_eq!(policy().write_class(&Method::POST, &seg("mfa/second-factor/register/begin")), None);
        assert!(!policy().read_refused(&seg("auth/session")));
        assert!(policy().read_refused(&seg("fetch-accounts/autoconfig")));
        assert!(policy().read_refused(&seg("fetch-accounts/3/import")));
        assert!(!policy().read_refused(&seg("fetch-accounts")), "the example accounts are listed");
        assert_eq!(policy().write_class(&Method::PUT, &seg("fetch-accounts/3/colour")), Some(Class::Write), "their colour can be picked");
        assert_eq!(policy().write_class(&Method::PUT, &seg("fetch-accounts/3")), None);
        // Calendar subscriptions would fetch from other servers: refused, reads too.
        assert_eq!(policy().write_class(&Method::POST, &seg("calendar/subscriptions")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("calendar/subscriptions/1")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("calendar/subscriptions/1/refresh")), None);
        assert!(policy().read_refused(&seg("calendar/subscriptions")));
        assert_eq!(policy().write_class(&Method::POST, &seg("calendar/caldav")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("calendar/caldav/1/calendars/2")), None);
        assert!(policy().read_refused(&seg("calendar/caldav")));
        assert!(!policy().read_refused(&seg("folders")));
        // A message's source is mail the visitor can already read.
        assert!(!policy().read_refused(&seg("messages/abc/42/raw")));
        // Export as mbox (many messages at once): refused, preparing and downloading.
        assert_eq!(policy().write_class(&Method::POST, &seg("export/mbox")), None);
        assert!(policy().read_refused(&seg("export/mbox/abc")));
        // Files: the seeded files can be browsed, opened and arranged; no new bytes.
        assert!(!policy().read_refused(&seg("files")) && !policy().read_refused(&seg("files/3/content")) && !policy().read_refused(&seg("files/sources/mail-attachments")));
        assert_eq!(policy().write_class(&Method::POST, &seg("files/folders")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PATCH, &seg("files/3")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::DELETE, &seg("files/3")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("files/3/restore")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PUT, &seg("files/3/tags/t1")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PUT, &seg("files/3/versions/4/pin")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("files")), None, "uploads");
        assert_eq!(policy().write_class(&Method::POST, &seg("files/new")), None, "new documents");
        assert_eq!(policy().write_class(&Method::PUT, &seg("files/3/content")), None, "new versions");
        assert_eq!(policy().write_class(&Method::POST, &seg("files/trash/empty")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("messages/abc/1/attachments/0/save-to-files")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("messages/abc/1/images/save-to-files")), None, "pictures in a mail's text");
        // The editors are read-only in the demo: nothing they hand back is kept.
        assert_eq!(policy().write_class(&Method::POST, &seg("files/3/image-edit")), None, "picture edits");
        assert_eq!(policy().write_class(&Method::POST, &seg("files/sources/chat-files/save")), None, "chat files saved to Files");
        // Imports bring outside data in.
        for p in ["files/import/drive", "files/import/takeout", "files/import/4/resume", "files/import/4/stop"] {
            assert_eq!(policy().write_class(&Method::POST, &seg(p)), None, "{p}");
        }
        assert_eq!(policy().write_class(&Method::DELETE, &seg("files/import/4")), None);
        assert_eq!(policy().row_cap(&Method::POST, &seg("files/folders")), Some(("files", 300)));
        // Notes: the seeded notebook can be written and arranged; no new bytes
        // from outside (uploads, Trilium imports) and no emptying the trash.
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/notes")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PATCH, &seg("notebook/notes/n1")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/notes/n1/clone")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/entries/e1/move")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/day/2026-12-17")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/notes/n1/revisions/4/restore")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/notes/n1/attachments/from")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/from-mail")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/notes/n1/attachments")), None, "uploads");
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/trash/empty")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("notebook/import/trilium")), None);
        assert_eq!(policy().write_class(&Method::DELETE, &seg("notebook/import/3")), None);
        assert!(!policy().read_refused(&seg("notebook/tree")) && !policy().read_refused(&seg("notebook/export")));
        assert_eq!(policy().row_cap(&Method::POST, &seg("notebook/notes")), Some(("notes", 400)));
        assert_eq!(policy().row_cap(&Method::POST, &seg("notebook/day/2026-12-17")), Some(("notes", 400)));
        assert_eq!(policy().row_cap(&Method::POST, &seg("notebook/notes/n1/clone")), Some(("note_tree", 600)));
                // Tasks of Rave's own work in the demo; CalDAV and Google task lists do not.
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PATCH, &seg("tasks/abc")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::DELETE, &seg("tasks/abc")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/lists")), Some(Class::Write));
        // Boards of those lists too (local state, cleared by the hourly reset).
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/lists/1/board")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/abc/place")), Some(Class::Write));
        assert!(!policy().read_refused(&seg("tasks/lists/1/board")));
        // Labels, milestones, the release and comments of those lists.
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/lists/1/labels")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/lists/1/milestones")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/lists/1/release")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/abc/comments")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::DELETE, &seg("tasks/abc/comments/c1")), Some(Class::Write));
        assert_eq!(policy().row_cap(&Method::POST, &seg("tasks/abc/comments")), Some(("task_comments", 300)));
        assert!(!policy().read_refused(&seg("tasks/abc/comments")) && !policy().read_refused(&seg("tasks/abc/history")));
        // A card's chat thread and a shared board's notifications: shared boards only.
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/abc/comments/thread")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/lists/1/notify")), None);
        assert!(!policy().read_refused(&seg("tasks")) && !policy().read_refused(&seg("tasks/lists")) && !policy().read_refused(&seg("tasks/abc/mail")));
        assert_eq!(policy().write_class(&Method::PUT, &seg("calendar/caldav/1/tasks")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("calendar/caldav/1/task-lists/2")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/google/1")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/google/1/lists/2")), None);
        // Shared boards would reach the chat server: all refused.
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/boards")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/boards/invites/r/join")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/boards/invites/r/decline")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/lists/1/members")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/lists/1/members/u")), None);
        assert_eq!(policy().write_class(&Method::DELETE, &seg("tasks/lists/1/members/u")), None);
        assert_eq!(policy().write_class(&Method::PUT, &seg("tasks/lists/1/sharing")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/lists/1/leave")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tasks/lists/1/share")), None);
        // Google Contacts would reach Google: the switch is refused, its summary too.
        assert_eq!(policy().write_class(&Method::PUT, &seg("contacts/google/1")), None);
        assert_eq!(policy().write_class(&Method::DELETE, &seg("contacts/google/1/summary")), None);
    }

    #[cfg(feature = "matrix")]
    #[test]
    fn chat_in_the_seeded_rooms_only() {
        // Reading and writing in joined rooms.
        assert_eq!(policy().write_class(&Method::POST, &seg("chat/rooms/!r:chat.internal/messages")), Some(Class::Chat));
        assert_eq!(policy().write_class(&Method::PUT, &seg("chat/rooms/!r:chat.internal/events/$e")), Some(Class::Chat), "an edit");
        assert_eq!(policy().write_class(&Method::POST, &seg("chat/rooms/!r/events/$e/forward")), Some(Class::Chat));
        assert_eq!(policy().write_class(&Method::DELETE, &seg("chat/rooms/!r/events/$e")), Some(Class::Write));
        for (m, p) in [
            (Method::POST, "chat/rooms/!r/events/$e/reactions"),
            (Method::DELETE, "chat/rooms/!r/events/$e/reactions"),
            (Method::POST, "chat/rooms/!r/events/$e/follow"),
            (Method::POST, "chat/rooms/!r/read"),
            (Method::PUT, "chat/rooms/!r/typing"),
            (Method::POST, "chat/rooms/!r/unread"),
            (Method::PUT, "chat/rooms/!r/notify"),
            (Method::POST, "chat/read-all"),
            (Method::POST, "chat/viewing"),
            (Method::PUT, "chat/saved"),
            (Method::DELETE, "chat/saved"),
            (Method::POST, "chat/connect/internal"),
        ] {
            assert_eq!(policy().write_class(&m, &seg(p)), Some(Class::Write), "{m} {p}");
        }
        for p in ["chat/state", "chat/rooms", "chat/rooms/!r/timeline", "chat/rooms/!r/members", "chat/rooms/!r/media/$e", "chat/search", "chat/saved", "chat/crypto/state"] {
            assert!(!policy().read_refused(&seg(p)), "{p}");
        }
        // Uploads, new rooms and DMs, joining and leaving, turning chat off.
        for (m, p) in [
            (Method::POST, "chat/rooms/!r/attachments"),
            (Method::POST, "chat/direct"),
            (Method::POST, "chat/new"),
            (Method::POST, "chat/people"),
            (Method::POST, "chat/address"),
            (Method::POST, "chat/address/join"),
            (Method::POST, "chat/bridges/whatsapp/people"),
            (Method::POST, "chat/bridges/whatsapp/chats"),
            (Method::POST, "chat/rooms/!r/join"),
            (Method::POST, "chat/rooms/!r/leave"),
            (Method::DELETE, "chat/connect"),
            (Method::POST, "chat/crypto/recover"),
            (Method::POST, "chat/crypto/verify"),
            // An external Matrix account.
            (Method::POST, "chat/connect/password"),
            (Method::POST, "chat/connect/discover"),
            (Method::POST, "chat/connect/oauth/start"),
            (Method::POST, "chat/connect/device-code"),
            (Method::DELETE, "chat/connect/device-code"),
            (Method::DELETE, "chat/connect/external"),
            // Bridges.
            (Method::POST, "chat/bridges/whatsapp/login"),
            (Method::POST, "chat/bridges/whatsapp/login/l1/input"),
            (Method::DELETE, "chat/bridges/whatsapp/login/l1"),
            (Method::DELETE, "chat/bridges/whatsapp/logins/u1"),
            // Agents (MCP is off in the demo; its chat.send with it).
            (Method::POST, "mcp"),
        ] {
            assert_eq!(policy().write_class(&m, &seg(p)), None, "{m} {p}");
        }
        for p in ["chat/bridges", "chat/bridges/whatsapp/login", "chat/bridges/whatsapp/capabilities", "chat/connect/device-code", "chat/connect/oauth/callback"] {
            assert!(policy().read_refused(&seg(p)), "{p}");
        }
    }

    #[test]
    fn chat_pictures_only_from_the_demo_homeserver() {
        let server = Some("chat.internal");
        let path = seg("chat/avatar");
        assert!(!chat_avatar_refused(&path, Some("account=main&mxc=mxc%3A%2F%2Fchat.internal%2Fabc&size=48"), server));
        assert!(!chat_avatar_refused(&path, Some("mxc=mxc://Chat.Internal/abc"), server));
        assert!(chat_avatar_refused(&path, Some("mxc=mxc%3A%2F%2Fmatrix.example.org%2Fabc"), server));
        assert!(chat_avatar_refused(&path, Some("mxc=mxc://chat.internal.example.org/abc"), server));
        assert!(chat_avatar_refused(&path, Some("mxc=mxc://chat.internal/a&mxc=mxc://matrix.example.org/b"), server), "one picture");
        assert!(chat_avatar_refused(&path, None, server));
        assert!(chat_avatar_refused(&path, Some("mxc=mxc://chat.internal/abc"), None), "no homeserver: none");
        assert!(!chat_avatar_refused(&seg("chat/rooms"), None, None), "other reads are not pictures");
    }

    #[test]
    fn chat_reactions_are_short_and_never_pictures() {
        let path = seg("chat/rooms/!r/events/$e/reactions");
        let react = |key: &str| chat_change_refused(&Method::POST, &path, Some(&serde_json::json!({ "key": key }))).map(|r| r.status());
        assert_eq!(react("👍"), None);
        assert_eq!(react("on it"), None);
        assert_eq!(react("mxc://chat.internal/emoji"), Some(StatusCode::FORBIDDEN));
        assert_eq!(react(" MXC://matrix.example.org/x"), Some(StatusCode::FORBIDDEN));
        assert_eq!(react(&"x".repeat(65)), Some(StatusCode::PAYLOAD_TOO_LARGE));
        assert_eq!(chat_change_refused(&Method::POST, &seg("chat/rooms/!r/messages"), Some(&serde_json::json!({ "body": "mxc://x/y" }))).map(|r| r.status()), None);
    }

    #[test]
    fn chat_settings_that_reach_outside_stop_the_start() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(chat_env_problem(env(&[])), None);
        assert_eq!(chat_env_problem(env(&[("MATRIX_MODE", "internal"), ("MATRIX_EXTERNAL", "off")])), None);
        assert!(chat_env_problem(env(&[("MATRIX_MODE", "internal"), ("MATRIX_EXTERNAL", "on")])).is_some());
        assert!(chat_env_problem(env(&[("MATRIX_EXTERNAL", " True ")])).is_some());
        assert!(chat_env_problem(env(&[("MATRIX_ALLOWED_PRIVATE_HOSTS", "10.0.0.0/8")])).is_some());
        assert!(chat_env_problem(env(&[("MATRIX_MODE", "external")])).is_some());
    }

    #[test]
    fn chat_messages_have_their_own_count() {
        let mut c = cfg();
        c.chat_sends_per_hour = 2;
        let l = Limiter::default();
        let t = Instant::now();
        let a: IpAddr = "203.0.113.9".parse().unwrap();
        assert!(l.check(&c, a, Class::Chat, None, t).is_ok());
        assert!(l.check(&c, a, Class::Chat, None, t).is_ok());
        assert!(l.check(&c, a, Class::Chat, None, t).is_err());
        assert!(l.check(&c, a, Class::Send, None, t).is_ok(), "mail is counted apart");
        assert!(l.check(&c, a, Class::Chat, None, t + Duration::from_secs(3601)).is_ok());
    }

    #[test]
    fn heavy_tag_jobs_are_refused() {
        assert_eq!(policy().write_class(&Method::PUT, &seg("tags/sidebar")), Some(Class::Write));
        // Merge, restore as folder, archive as tags and resuming a job run
        // over many messages: refused (DEMO_MODE).
        assert_eq!(policy().write_class(&Method::POST, &seg("tags/t1/merge")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tags/t1/restore")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("folders/f1/archive-as-tags")), None);
        // Emptying the trash or spam would leave the shared demo mailbox bare.
        assert_eq!(policy().write_class(&Method::POST, &seg("folders/f1/empty")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("folders/f1/mark-all-read")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("folders/mark-all-read")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::POST, &seg("tag-jobs/j1/resume")), None);
        // "Select all N matching": counting is a search; the actions and their undo are refused.
        assert_eq!(policy().write_class(&Method::POST, &seg("bulk-jobs/count")), Some(Class::Search));
        assert_eq!(policy().write_class(&Method::POST, &seg("bulk-jobs")), None);
        assert_eq!(policy().write_class(&Method::POST, &seg("tag-jobs/j1/undo")), None);
        // Stopping or dismissing a job is still fine.
        assert_eq!(policy().write_class(&Method::POST, &seg("tag-jobs/j1/cancel")), Some(Class::Write));
        assert_eq!(policy().write_class(&Method::DELETE, &seg("tag-jobs/j1")), Some(Class::Write));
    }

    #[test]
    fn frame_ancestors_are_plain_origins() {
        assert_eq!(frame_ancestors("https://docs.example.com, http://localhost:8099").unwrap(), vec!["https://docs.example.com", "http://localhost:8099"]);
        assert!(frame_ancestors("").unwrap().is_empty());
        for bad in ["*", "https://*.example.com", "http://docs.example.com", "https://a.example;script-src", "javascript:alert(1)", "https://"] {
            assert!(frame_ancestors(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cookies_for_another_site() {
        let c = "rav_session_a=t; HttpOnly; SameSite=Strict; Path=/; Max-Age=60";
        assert_eq!(rewrite_cookie(c, "none"), "rav_session_a=t; HttpOnly; Path=/; Max-Age=60; Secure; SameSite=None; Partitioned");
        assert_eq!(rewrite_cookie("a=b; Secure; SameSite=Strict", "lax"), "a=b; Secure; SameSite=Lax");
    }

    #[tokio::test]
    async fn the_sink_keeps_mail_in_the_demo_domain() {
        let mut config = crate::config::AppConfig::test_defaults();
        config.demo = DemoConfig { mode: true, user: Some("alex@example.com".into()), ..Default::default() };
        let sink = DemoSink::new(&config);
        let creds = SmtpCredentials {
            host: "smtp.example.com".into(),
            connect_host: "smtp.example.com".into(),
            connect_hosts: Vec::new(),
            port: 587,
            tls: true,
            email: "alex@example.com".into(),
            password: "x".into(),
            tls_params: None,
            starttls: None,
            xoauth2: false,
        };
        let msg = SendableMessage {
            from: "alex@example.com".into(),
            to: vec!["Sam <sam@example.com>".into(), "someone@elsewhere.example".into()],
            cc: vec!["ALEX@Example.com".into()],
            bcc: vec!["x@example.org".into()],
            subject: "Hi".into(),
            text_body: "Hello".into(),
            html_body: None,
            in_reply_to: None,
            reply_to: None,
            references: None,
            attachments: vec![],
            auto_submitted: false,
            filter_forward: false,
            pgp: None,
            calendar: None,
        };
        assert_eq!(sink.local_recipients(&msg), vec!["sam@example.com", "alex@example.com"]);
        // What lands in the shared mailbox: from the demo identity, marked, plain text.
        let html = SendableMessage {
            from: "Someone Else <alex@example.com>".into(),
            text_body: String::new(),
            html_body: Some("<p>Hi <img src=\"data:image/png;base64,AAAA\"><b>there</b></p>".into()),
            ..msg.clone()
        };
        let copy = sink.visitor_copy(&html);
        assert_eq!(copy.from, "alex@example.com");
        assert_eq!(copy.subject, "[Demo visitor] Hi");
        assert!(copy.html_body.is_none() && copy.attachments.is_empty());
        assert!(copy.text_body.contains("Hi") && copy.text_body.contains("there") && !copy.text_body.contains("data:"), "{}", copy.text_body);
        assert_eq!(sink.visitor_copy(&copy).subject, "[Demo visitor] Hi", "marked once");
        config.demo.name = Some("Alex Morgan".into());
        assert_eq!(DemoSink::new(&config).visitor_copy(&html).from, "Alex Morgan <alex@example.com>");
        // No LMTP_HOST: nothing is delivered, the send still "works".
        assert!(sink.send_message(&creds, &msg).await.is_ok());
        let bad = SendableMessage { to: vec!["not an address".into()], ..msg };
        assert!(matches!(sink.send_message(&creds, &bad).await, Err(SmtpError::InvalidAddress(_))));
    }

    #[test]
    fn limits_per_client_and_window() {
        let mut c = cfg();
        c.sends_per_hour = 2;
        c.drafts_per_hour = 1;
        let l = Limiter::default();
        let t = Instant::now();
        let a: IpAddr = "203.0.113.5".parse().unwrap();
        let b: IpAddr = "203.0.113.6".parse().unwrap();
        assert!(l.check(&c, a, Class::Send, None, t).is_ok());
        assert!(l.check(&c, a, Class::Send, None, t).is_ok());
        assert!(l.check(&c, a, Class::Send, None, t).is_err());
        assert!(l.check(&c, b, Class::Send, None, t).is_ok(), "another client has its own count");
        assert!(l.check(&c, a, Class::Send, None, t + Duration::from_secs(3601)).is_ok(), "the window slides");
        // Saving the same draft again is free; a second new draft is not.
        assert!(l.check(&c, a, Class::Draft, Some("d1".into()), t).is_ok());
        assert!(l.check(&c, a, Class::Draft, Some("d1".into()), t).is_ok());
        assert!(l.check(&c, a, Class::Draft, Some("d2".into()), t).is_err());
        // One IPv6 /56 is one client.
        let x: IpAddr = "2001:db8:1:200::1".parse().unwrap();
        let y: IpAddr = "2001:db8:1:2ff:ffff::9".parse().unwrap();
        let z: IpAddr = "2001:db8:1:300::1".parse().unwrap();
        assert_eq!(client_key(x), client_key(y));
        assert_ne!(client_key(x), client_key(z));
    }

    #[test]
    fn all_clients_together_have_a_limit_too() {
        let mut c = cfg();
        c.sends_per_hour = 2;
        c.global_factor = 3;
        let l = Limiter::default();
        let t = Instant::now();
        for i in 0..6u8 {
            let ip = IpAddr::from([198, 51, 100, i]);
            assert!(l.check(&c, ip, Class::Send, None, t).is_ok(), "{i}");
        }
        let fresh = IpAddr::from([198, 51, 100, 200]);
        assert!(l.check(&c, fresh, Class::Send, None, t).is_err(), "6 sends over all clients: full");
        assert!(l.check(&c, fresh, Class::Search, None, t).is_ok(), "per class");
        assert!(l.check(&c, fresh, Class::Send, None, t + Duration::from_secs(3601)).is_ok());
        // A client over its own limit does not use up everyone's.
        let l = Limiter::default();
        let a = IpAddr::from([198, 51, 100, 1]);
        for _ in 0..10 {
            let _ = l.check(&c, a, Class::Send, None, t);
        }
        for i in 2..6u8 {
            assert!(l.check(&c, IpAddr::from([198, 51, 100, i]), Class::Send, None, t).is_ok(), "{i}");
        }
    }

    #[test]
    fn a_full_table_shares_an_overflow_count_instead_of_refusing() {
        let mut c = cfg();
        c.writes_per_minute = 1;
        c.global_factor = 1_000_000;
        let l = Limiter::default();
        let t = Instant::now();
        {
            let mut w = l.inner.lock().unwrap();
            for i in 0..MAX_KEYS as u32 {
                w.map.insert((Who::Client(IpAddr::from(i.to_be_bytes())), Class::Write), VecDeque::from([(t, None)]));
            }
        }
        // Nothing stale to prune: newcomers share the overflow count.
        let newcomer = IpAddr::from([203, 0, 113, 77]);
        assert!(l.check(&c, newcomer, Class::Write, None, t).is_ok());
        assert!(l.inner.lock().unwrap().map.contains_key(&(Who::Overflow, Class::Write)));
        assert!(!l.inner.lock().unwrap().map.contains_key(&(Who::Client(newcomer), Class::Write)));
        // An hour later the old keys are pruned and newcomers get their own.
        let later = t + Duration::from_secs(3700);
        assert!(l.check(&c, newcomer, Class::Write, None, later).is_ok());
        assert!(l.inner.lock().unwrap().map.contains_key(&(Who::Client(newcomer), Class::Write)));
    }

    #[test]
    fn text_fields_are_short() {
        assert_eq!(oversized_field(&serde_json::json!({"name": "a".repeat(1024)})), None);
        assert_eq!(oversized_field(&serde_json::json!({"name": "a".repeat(1025)})).as_deref(), Some("name"));
        assert_eq!(oversized_field(&serde_json::json!({"description": "a".repeat(8000)})), None);
        assert_eq!(oversized_field(&serde_json::json!({"a": [{"value": "a".repeat(2000)}]})).as_deref(), Some("value"));
        assert_eq!(oversized_field(&serde_json::json!(["a".repeat(2000)])).as_deref(), Some(""));
    }

    #[test]
    fn row_caps_only_for_changes_that_add_rows() {
        assert_eq!(policy().row_cap(&Method::POST, &seg("contacts")), Some(("contacts", 200)));
        assert_eq!(policy().row_cap(&Method::POST, &seg("contact-groups/g1/members")), Some(("contact_group_members", 300)));
        assert_eq!(policy().row_cap(&Method::DELETE, &seg("contacts/c1")), None);
        assert_eq!(policy().row_cap(&Method::PUT, &seg("filters/f1")), None);
    }
}
