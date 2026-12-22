//! Rave as a CalDAV server (#15) for phones and desktop calendar apps
//! (DAVx⁵, iOS/macOS Calendar, Thunderbird): the user's own calendars and
//! those shared with them, two-way. VEVENT only (no tasks, no CardDAV).
//!
//! ```text
//! /.well-known/caldav                    301 -> {base}/dav/
//! /dav/principals/{login}/               principal (calendar-home-set, ...)
//! /dav/calendars/{login}/                calendar home (Depth 1: the collections)
//! /dav/calendars/{login}/{uid}/          an own calendar (`calendars.uid`)
//! /dav/calendars/{login}/s-{share}/      a calendar shared with the user
//! /dav/calendars/{login}/fb-{share}/     free/busy of a calendar shared with the
//!                                        user (hidden; free-busy-query only)
//! /dav/calendars/{login}/inbox/, outbox/ scheduling inbox (always empty) and
//!                                        outbox (POST a VFREEBUSY request)
//! /dav/calendars/{login}/{coll}/{name}   one event (master + changed occurrences)
//! ```
//!
//! - **Auth**: HTTP Basic, the login and an app password with
//!   [`SCOPE_CALENDAR_DAV`] (Settings → Security → *Calendars on your
//!   phone*), checked by `crate::webdav` before this module is reached; the
//!   account password never works, so two-step verification and SSO-only
//!   accounts hold. `{login}` must be the token's login (else 404).
//! - **Shared calendars** are reached only through
//!   `calendar::sharing::on_shared_calendar`, which reads the share again on
//!   every request (a removed member gets 404 at once). Read members get a
//!   read-only collection (`current-user-privilege-set` = read; writes 403
//!   `need-privileges`); the organizer rule (`sharing::check_organizer`)
//!   holds for every writer of an event with guests, the owner too.
//! - **Sync**: ctag and `sync-token` come from `calendar_changes` (V155
//!   triggers, so web, MCP and phone changes all count); ETags hash the
//!   rows' revisions. `sync-collection` (RFC 6578), `calendar-multiget`,
//!   `calendar-query` with a VEVENT time-range or UID match.
//! - **Round trip**: the object a client PUT is kept (`raw_ical`) and served
//!   back unchanged until Rave changes the event ([`ical_map`]).
//! - **Scheduling**: `calendar-auto-schedule` is advertised; PUT/DELETE call
//!   [`sched::on_event_changed`].
//! - **Free/busy** (#20, [`crate::calendar::freebusy`]): `free-busy-query`
//!   on the user's own and read/write-shared calendars, and on `fb-{share}`
//!   for any share (a free/busy member's only way in: busy times, nothing
//!   else); a VFREEBUSY REQUEST POSTed to the outbox answers for the user
//!   and for logins that share a calendar with them (iOS *Availability*),
//!   anyone else 3.7 as an unknown address. Free/busy calendars are never
//!   listed as calendar collections.
//! - **Limits**: 300 requests per app password per 5 minutes and 4 at once
//!   ([`rate`]), objects ≤ 512 kB, XML bodies ≤ 256 kB, multiget ≤ 1000
//!   hrefs, 20 000 events and 50 MB of objects per calendar, 16 MB of
//!   calendar data per answer ([`MAX_RESPONSE_BYTES`]: sync-collection is cut
//!   with a token to go on from, other reports refused with 507). Off with
//!   `CALDAV_SERVER_ENABLED=false`; always off in the demo.
//!
//! [`SCOPE_CALENDAR_DAV`]: crate::auth::app_tokens::SCOPE_CALENDAR_DAV

pub mod ical_map;
pub mod range;
pub mod rate;
pub mod sched;
pub mod store;
pub mod xml;

use std::collections::{HashMap, HashSet};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, OptionalExtension};

use crate::auth::app_tokens::VerifiedToken;
use crate::calendar::sharing::{self, ShareError};
use crate::dav::escape;
use crate::db::calendar::UpdateEvent;
use crate::routes::AppServices;
use crate::webdav::xml::{self as wx, Name, Propfind};
use ical_map::{Fields, Projected, Refusal};
use xml::{APPLE, CALDAV, CS};

/// The DAV classes and CalDAV features this server offers (OPTIONS).
pub const DAV_HEADER: &str = "1, 3, calendar-access, calendar-auto-schedule, extended-mkcol";
pub const ALLOW: &str = "OPTIONS, GET, HEAD, PUT, DELETE, POST, PROPFIND, PROPPATCH, REPORT, MKCALENDAR, MKCOL";
/// Largest XML request body.
const MAX_XML: usize = 256 * 1024;
/// Prefix of a shared calendar's collection name.
const SHARED: &str = "s-";
/// Prefix of the hidden free/busy collection of a calendar shared with the user.
const FREEBUSY: &str = "fb-";
/// The scheduling inbox and outbox (RFC 6638) in the calendar home.
const INBOX: &str = "inbox";
const OUTBOX: &str = "outbox";
/// Most attendees asked about in one VFREEBUSY request.
const MAX_FREEBUSY_ATTENDEES: usize = 100;
/// Calendar data (bytes) in one answer: a REPORT or PROPFIND over it is
/// refused with 507 `number-of-matches-within-limits`, a sync-collection is
/// cut with a token to go on from. Clients fetch data in batches (DAVx⁵
/// multigets ten objects, iOS and Thunderbird a few dozen), far below it.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// What sync tokens start with (then `<collection>/<change>`).
const TOKEN_PREFIX: &str = "https://rave/sync/";

/// Whether `path` (below `BASE_PATH`) is the CalDAV server's.
pub fn is_caldav_path(path: &str) -> bool {
    ["/dav/principals", "/dav/calendars"].iter().any(|p| path == *p || path.strip_prefix(p).is_some_and(|r| r.starts_with('/')))
}

/// OPTIONS: answered without credentials (clients probe first).
pub fn options() -> Response {
    let mut res = StatusCode::OK.into_response();
    let h = res.headers_mut();
    h.insert("dav", HeaderValue::from_static(DAV_HEADER));
    h.insert(header::ALLOW, HeaderValue::from_static(ALLOW));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    res
}

/// `/.well-known/caldav` (RFC 6764): 301 to `{BASE_PATH}/dav/`, where a
/// calendar app finds the user's principal. Any method (clients PROPFIND it);
/// no credentials. 404 when the CalDAV server is off and in the demo.
pub async fn well_known(axum::Extension(config): axum::Extension<std::sync::Arc<crate::config::AppConfig>>) -> Response {
    if !config.caldav_server_on() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let base = config.base_path.as_deref().unwrap_or_default().trim_end_matches('/');
    let mut res = StatusCode::MOVED_PERMANENTLY.into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("{base}/dav/")) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res
}

/// A path segment written into an href (`@` kept, as clients expect in principals).
fn enc(s: &str) -> String {
    crate::webdav::path::encode(s).replace("%40", "@")
}

/// The principal URL of a login.
pub fn principal_href(base: &str, login: &str) -> String {
    format!("{base}/dav/principals/{}/", enc(login))
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A refusal: a status and an optional XML `error` body.
#[derive(Debug)]
pub struct Fail {
    status: StatusCode,
    body: Option<String>,
}

impl Fail {
    fn new(status: StatusCode) -> Self {
        Fail { status, body: None }
    }

    /// 403 (or another status) with a precondition: `D:name` or `C:name`.
    fn cond(status: StatusCode, ns_caldav: bool, condition: &str, href: Option<&str>) -> Self {
        let prefix = if ns_caldav { "C" } else { "D" };
        let inner = href.map(|h| format!("<D:href>{}</D:href>", escape(h))).unwrap_or_default();
        let el = if inner.is_empty() { format!("<{prefix}:{condition}/>") } else { format!("<{prefix}:{condition}>{inner}</{prefix}:{condition}>") };
        Fail {
            status,
            body: Some(format!("{}<D:error xmlns:D=\"DAV:\" xmlns:C=\"{CALDAV}\">{el}</D:error>", wx::HEAD)),
        }
    }

    fn not_found() -> Self {
        Fail::new(StatusCode::NOT_FOUND)
    }

    fn read_only() -> Self {
        Fail::cond(StatusCode::FORBIDDEN, false, "need-privileges", None)
    }

    fn internal(e: impl std::fmt::Display) -> Self {
        tracing::warn!(error = %e, "CalDAV: database error");
        Fail::new(StatusCode::INTERNAL_SERVER_ERROR)
    }

    fn into_response(self) -> Response {
        match self.body {
            Some(b) => {
                let mut r = (self.status, b).into_response();
                r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml; charset=utf-8"));
                r
            }
            None => self.status.into_response(),
        }
    }
}

fn share_fail(e: ShareError) -> Fail {
    match e {
        ShareError::Db(e) => Fail::internal(e),
        _ => Fail::not_found(),
    }
}

type Res = Result<Response, Fail>;

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// What a path names.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    Principal,
    Home,
    Coll(String),
    Resource(String, String),
}

/// The target of a path below `/dav/` for `login` (`None`: 404).
fn target(path: &str, login: &str) -> Option<Target> {
    let rest = path.strip_prefix("/dav/")?;
    let segs: Vec<String> = rest.split('/').filter(|s| !s.is_empty()).map(crate::webdav::path::decode).collect::<Option<_>>()?;
    let mine = |l: &String| l.trim().eq_ignore_ascii_case(login.trim());
    match segs.as_slice() {
        [p, l] if p == "principals" && mine(l) => Some(Target::Principal),
        [c, l] if c == "calendars" && mine(l) => Some(Target::Home),
        [c, l, coll] if c == "calendars" && mine(l) => Some(Target::Coll(coll.clone())),
        [c, l, coll, name] if c == "calendars" && mine(l) => Some(Target::Resource(coll.clone(), name.clone())),
        _ => None,
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// The ETags an `If-Match` lists (`*` as is).
fn if_match(headers: &HeaderMap) -> Option<Vec<String>> {
    let raw = header(headers, "if-match")?;
    Some(raw.split(',').map(|t| t.trim().trim_start_matches("W/").trim_matches('"').to_string()).filter(|t| !t.is_empty()).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Depth {
    Zero,
    One,
    Infinity,
}

fn depth(headers: &HeaderMap) -> Result<Depth, Fail> {
    match header(headers, "depth") {
        Some("0") => Ok(Depth::Zero),
        Some("1") => Ok(Depth::One),
        None => Ok(Depth::Infinity),
        Some(d) if d.eq_ignore_ascii_case("infinity") => Ok(Depth::Infinity),
        Some(_) => Err(Fail::new(StatusCode::BAD_REQUEST)),
    }
}

async fn read_body(body: Body, max: usize) -> Result<Vec<u8>, Fail> {
    axum::body::to_bytes(body, max).await.map(|b| b.to_vec()).map_err(|_| Fail::new(StatusCode::PAYLOAD_TOO_LARGE))
}

fn multistatus(body: String) -> Response {
    let mut res = (StatusCode::MULTI_STATUS, body).into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml; charset=utf-8"));
    res
}

/// Calendar data put into one answer so far (see [`MAX_RESPONSE_BYTES`]).
#[derive(Default)]
struct Budget(usize);

impl Budget {
    /// Counts an object; `false`: the answer is over the limit with it.
    fn spend(&mut self, body: Option<&str>) -> bool {
        self.0 += body.map_or(0, str::len);
        self.0 <= MAX_RESPONSE_BYTES
    }
}

/// 507 for an answer that would carry more than [`MAX_RESPONSE_BYTES`].
fn too_much() -> Fail {
    Fail::cond(StatusCode::INSUFFICIENT_STORAGE, false, "number-of-matches-within-limits", None)
}

fn status_response(href: &str, status: &str) -> String {
    format!("<D:response><D:href>{}</D:href><D:status>HTTP/1.1 {status}</D:status></D:response>", escape(href))
}

// ---------------------------------------------------------------------------
// Collections
// ---------------------------------------------------------------------------

/// What the caller may do in a collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Own,
    Read,
    Write,
}

/// A calendar collection as reached for this request.
#[derive(Debug, Clone)]
struct Coll {
    /// The path segment.
    name: String,
    /// `calendars.id` in the database that holds it.
    cal_id: i64,
    display: String,
    color: String,
    order: i64,
    access: Access,
    owner_login: String,
    owner_hash: String,
    /// Who may organize its events now (`sharing::Organizers`).
    organizers: sharing::Organizers,
    is_default: bool,
    /// The calendar's newest change, and the highest pruned one.
    ctag: i64,
    pruned: i64,
}

impl Coll {
    fn writable(&self) -> bool {
        self.access != Access::Read
    }

    fn sync_token(&self) -> String {
        format!("{TOKEN_PREFIX}{}/{}", self.name, self.ctag.max(self.pruned))
    }
}

/// `#rrggbbFF` of a palette colour.
fn hex_color(name: &str) -> String {
    let (r, g, b) = crate::calendar::store::PALETTE.iter().find(|(n, _)| *n == name).map_or((0x3b, 0x82, 0xf6), |(_, c)| *c);
    format!("#{r:02X}{g:02X}{b:02X}FF")
}

/// The palette colour nearest to a client's `#rrggbb[aa]`.
fn palette_color(v: &str) -> Option<&'static str> {
    let v = v.trim();
    let hex = v.strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(crate::calendar::store::nearest_color(&v[..7]))
}

fn own_coll(c: &Connection, uid: &str, login: &str, user_hash: &str, writers: &HashMap<String, Vec<String>>) -> Result<Option<Coll>, String> {
    let row: Option<(i64, String, String, i64, bool)> = c
        .query_row("SELECT id, name, color, position, is_default FROM calendars WHERE uid = ?1", [uid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0))
        })
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((id, name, color, position, is_default)) = row else { return Ok(None) };
    let (ctag, pruned) = store::sync_state(c, id)?;
    Ok(Some(Coll {
        name: uid.to_string(),
        cal_id: id,
        display: if name.is_empty() { "Rave".to_string() } else { name },
        color,
        order: position,
        access: Access::Own,
        owner_login: login.to_string(),
        owner_hash: user_hash.to_string(),
        organizers: sharing::Organizers { owner: login.to_string(), members: writers.get(uid).cloned().unwrap_or_default() },
        is_default,
        ctag,
        pruned,
    }))
}

fn shared_coll(c: &Connection, s: &sharing::Shared) -> Result<Coll, String> {
    let (ctag, pruned) = store::sync_state(c, s.calendar_id)?;
    let name = if s.name.is_empty() { "Rave" } else { &s.name };
    Ok(Coll {
        name: format!("{SHARED}{}", s.share.id),
        cal_id: s.calendar_id,
        display: format!("{name} ({})", s.owner_name),
        color: s.color(),
        order: 1000,
        access: if s.share.role == sharing::Role::Write { Access::Write } else { Access::Read },
        owner_login: s.share.owner_login.clone(),
        owner_hash: s.share.owner_hash.clone(),
        organizers: s.organizers.clone(),
        is_default: false,
        ctag,
        pruned,
    })
}

/// Whether a client may name a new calendar `name` (MKCALENDAR).
fn new_coll_name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.to_ascii_lowercase().starts_with(SHARED)
        && !name.to_ascii_lowercase().starts_with(FREEBUSY)
        && !matches!(name.to_ascii_lowercase().as_str(), "." | ".." | "inbox" | "outbox" | "notifications")
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

/// The scheduling inbox or outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedBox {
    Inbox,
    Outbox,
}

/// What a property is asked of.
enum Kind<'a> {
    Principal,
    Home,
    Coll(&'a Coll),
    Box(SchedBox),
    Resource { etag: &'a str, data: Option<&'a str> },
}

const PRIV_READ: &str = "<D:privilege><D:read/></D:privilege><D:privilege><D:read-current-user-privilege-set/></D:privilege>";
/// RFC 4791 §6.1.1: busy times may be asked of every calendar one may read.
const PRIV_FREEBUSY: &str = "<D:privilege><C:read-free-busy/></D:privilege>";
const PRIV_WRITE: &str = "<D:privilege><D:write/></D:privilege><D:privilege><D:write-content/></D:privilege><D:privilege><D:write-properties/></D:privilege><D:privilege><D:bind/></D:privilege><D:privilege><D:unbind/></D:privilege>";

struct Ctx {
    services: AppServices,
    login: String,
    user_hash: String,
    base: String,
    /// The app password (scheduling sends as its user).
    token: VerifiedToken,
}

impl Ctx {
    fn principal(&self) -> String {
        principal_href(&self.base, &self.login)
    }

    fn home(&self) -> String {
        format!("{}/dav/calendars/{}/", self.base, enc(&self.login))
    }

    fn box_href(&self, b: SchedBox) -> String {
        self.coll_href(match b {
            SchedBox::Inbox => INBOX,
            SchedBox::Outbox => OUTBOX,
        })
    }

    fn coll_href(&self, coll: &str) -> String {
        format!("{}{}/", self.home(), enc(coll))
    }

    fn res_href(&self, coll: &str, name: &str) -> String {
        format!("{}{}", self.coll_href(coll), enc(name))
    }

    /// Where a collection's events are, for scheduling.
    fn place(&self, coll: &Coll) -> sched::Place {
        match coll.name.strip_prefix(SHARED) {
            Some(share) if coll.access != Access::Own => sched::Place::Shared(share.to_string()),
            _ => sched::Place::Own,
        }
    }

    fn env(&self) -> sharing::Env {
        sharing::Env::of(&self.services)
    }

    fn live(kind: &Kind) -> Vec<Name> {
        let d = |l: &str| Name::dav(l);
        let c = |l: &str| xml::name(CALDAV, l);
        match kind {
            Kind::Principal => vec![
                d("resourcetype"),
                d("displayname"),
                d("current-user-principal"),
                d("principal-URL"),
                d("owner"),
                c("calendar-home-set"),
                c("calendar-user-address-set"),
                c("calendar-user-type"),
                c("schedule-inbox-URL"),
                c("schedule-outbox-URL"),
            ],
            Kind::Box(SchedBox::Inbox) => vec![d("resourcetype"), d("owner"), d("current-user-principal"), d("current-user-privilege-set"), d("sync-token"), xml::name(CS, "getctag")],
            Kind::Box(SchedBox::Outbox) => vec![d("resourcetype"), d("owner"), d("current-user-principal"), d("current-user-privilege-set")],
            Kind::Home => vec![d("resourcetype"), d("displayname"), d("owner"), d("current-user-principal"), d("current-user-privilege-set")],
            Kind::Coll(_) => vec![
                d("resourcetype"),
                d("displayname"),
                d("owner"),
                d("current-user-principal"),
                d("current-user-privilege-set"),
                d("supported-report-set"),
                d("sync-token"),
                xml::name(CS, "getctag"),
                c("supported-calendar-component-set"),
                c("supported-calendar-data"),
                c("max-resource-size"),
                xml::name(APPLE, "calendar-color"),
                xml::name(APPLE, "calendar-order"),
            ],
            Kind::Resource { .. } => vec![d("resourcetype"), d("getetag"), d("getcontenttype")],
        }
    }

    fn href_el(h: &str) -> String {
        format!("<D:href>{}</D:href>", escape(h))
    }

    /// One property's XML, `None`: not there.
    fn prop(&self, kind: &Kind, n: &Name) -> Option<String> {
        let me = self.principal();
        let p = |inner: String, tag: &str| Some(format!("<{tag}>{inner}</{tag}>"));
        match (n.ns.as_str(), n.local.as_str(), kind) {
            ("DAV:", "current-user-principal", _) => p(Self::href_el(&me), "D:current-user-principal"),
            ("DAV:", "resourcetype", Kind::Principal) => Some("<D:resourcetype><D:collection/><D:principal/></D:resourcetype>".into()),
            ("DAV:", "resourcetype", Kind::Home) => Some("<D:resourcetype><D:collection/></D:resourcetype>".into()),
            ("DAV:", "resourcetype", Kind::Coll(_)) => Some("<D:resourcetype><D:collection/><C:calendar/></D:resourcetype>".into()),
            ("DAV:", "resourcetype", Kind::Resource { .. }) => Some("<D:resourcetype/>".into()),
            ("DAV:", "resourcetype", Kind::Box(SchedBox::Inbox)) => Some("<D:resourcetype><D:collection/><C:schedule-inbox/></D:resourcetype>".into()),
            ("DAV:", "resourcetype", Kind::Box(SchedBox::Outbox)) => Some("<D:resourcetype><D:collection/><C:schedule-outbox/></D:resourcetype>".into()),
            ("DAV:", "owner", Kind::Box(_)) => p(Self::href_el(&me), "D:owner"),
            ("DAV:", "current-user-privilege-set", Kind::Box(SchedBox::Inbox)) => {
                p(format!("{PRIV_READ}<D:privilege><C:schedule-deliver/></D:privilege>"), "D:current-user-privilege-set")
            }
            ("DAV:", "current-user-privilege-set", Kind::Box(SchedBox::Outbox)) => {
                p(format!("{PRIV_READ}<D:privilege><C:schedule-send/></D:privilege>"), "D:current-user-privilege-set")
            }
            ("DAV:", "sync-token", Kind::Box(SchedBox::Inbox)) => p(escape(&format!("{TOKEN_PREFIX}{INBOX}/0")), "D:sync-token"),
            (CS, "getctag", Kind::Box(SchedBox::Inbox)) => p("0".into(), "CS:getctag"),
            (CALDAV, "schedule-inbox-URL", Kind::Principal) => p(Self::href_el(&self.box_href(SchedBox::Inbox)), "C:schedule-inbox-URL"),
            (CALDAV, "schedule-outbox-URL", Kind::Principal) => p(Self::href_el(&self.box_href(SchedBox::Outbox)), "C:schedule-outbox-URL"),
            ("DAV:", "displayname", Kind::Principal | Kind::Home) => p(escape(&self.login), "D:displayname"),
            ("DAV:", "displayname", Kind::Coll(c)) => p(escape(&ical_map::xml_clean(&c.display)), "D:displayname"),
            ("DAV:", "principal-URL", Kind::Principal) => p(Self::href_el(&me), "D:principal-URL"),
            ("DAV:", "owner", Kind::Principal | Kind::Home) => p(Self::href_el(&me), "D:owner"),
            ("DAV:", "owner", Kind::Coll(c)) => p(Self::href_el(&principal_href(&self.base, &c.owner_login)), "D:owner"),
            ("DAV:", "current-user-privilege-set", Kind::Home) => {
                p(format!("{PRIV_READ}<D:privilege><D:bind/></D:privilege>"), "D:current-user-privilege-set")
            }
            ("DAV:", "current-user-privilege-set", Kind::Coll(c)) => {
                p(if c.writable() { format!("{PRIV_READ}{PRIV_FREEBUSY}{PRIV_WRITE}") } else { format!("{PRIV_READ}{PRIV_FREEBUSY}") }, "D:current-user-privilege-set")
            }
            ("DAV:", "supported-report-set", Kind::Coll(_)) => p(
                ["<C:calendar-multiget/>", "<C:calendar-query/>", "<C:free-busy-query/>", "<D:sync-collection/>"]
                    .iter()
                    .map(|r| format!("<D:supported-report><D:report>{r}</D:report></D:supported-report>"))
                    .collect(),
                "D:supported-report-set",
            ),
            ("DAV:", "sync-token", Kind::Coll(c)) => p(escape(&c.sync_token()), "D:sync-token"),
            ("DAV:", "getetag", Kind::Resource { etag, .. }) => p(format!("\"{}\"", escape(etag)), "D:getetag"),
            ("DAV:", "getcontenttype", Kind::Resource { .. }) => p(ical_map::CONTENT_TYPE.into(), "D:getcontenttype"),
            (CALDAV, "calendar-home-set", Kind::Principal) => p(Self::href_el(&self.home()), "C:calendar-home-set"),
            (CALDAV, "calendar-user-address-set", Kind::Principal) => {
                p(Self::href_el(&format!("mailto:{}", self.login)), "C:calendar-user-address-set")
            }
            (CALDAV, "calendar-user-type", Kind::Principal) => p("INDIVIDUAL".into(), "C:calendar-user-type"),
            (CALDAV, "supported-calendar-component-set", Kind::Coll(_)) => p("<C:comp name=\"VEVENT\"/>".into(), "C:supported-calendar-component-set"),
            (CALDAV, "supported-calendar-data", Kind::Coll(_)) => {
                p("<C:calendar-data content-type=\"text/calendar\" version=\"2.0\"/>".into(), "C:supported-calendar-data")
            }
            (CALDAV, "max-resource-size", Kind::Coll(_)) => p(ical_map::MAX_OBJECT_BYTES.to_string(), "C:max-resource-size"),
            // Objects stored before control characters were kept out, and text from the web, as XML allows.
            (CALDAV, "calendar-data", Kind::Resource { data: Some(d), .. }) => p(escape(&ical_map::xml_clean(d)), "C:calendar-data"),
            (CS, "getctag", Kind::Coll(c)) => p(c.ctag.max(c.pruned).to_string(), "CS:getctag"),
            (APPLE, "calendar-color", Kind::Coll(c)) => p(hex_color(&c.color), "A:calendar-color"),
            (APPLE, "calendar-order", Kind::Coll(c)) => p(c.order.to_string(), "A:calendar-order"),
            _ => None,
        }
    }

    fn response(&self, href: String, kind: &Kind, wanted: &Propfind) -> wx::Response {
        let mut r = wx::Response { href, found: Vec::new(), missing: Vec::new(), other: Vec::new() };
        match wanted {
            Propfind::Names => r.found = Self::live(kind).iter().map(Name::empty).collect(),
            Propfind::All(include) => {
                for n in Self::live(kind).iter().chain(include.iter()) {
                    match self.prop(kind, n) {
                        Some(x) if !r.found.contains(&x) => r.found.push(x),
                        Some(_) => {}
                        None => r.missing.push(n.clone()),
                    }
                }
            }
            Propfind::Props(names) => {
                for n in names {
                    match self.prop(kind, n) {
                        Some(x) => r.found.push(x),
                        None => r.missing.push(n.clone()),
                    }
                }
            }
        }
        r
    }
}

fn wants_data(p: &Propfind) -> bool {
    matches!(p, Propfind::Props(n) | Propfind::All(n) if n.iter().any(|n| n.ns == CALDAV && n.local == "calendar-data"))
}

fn write_all(responses: &[wx::Response], extra: &str) -> String {
    let mut out = String::from(xml::MULTISTATUS_OPEN);
    for r in responses {
        wx::write_response(&mut out, r);
    }
    out.push_str(extra);
    out.push_str(wx::MULTISTATUS_CLOSE);
    out
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

/// A request below `/dav/principals/` or `/dav/calendars/`, its app
/// password checked (scope `calendar:dav`) by `crate::webdav`.
pub async fn handle(services: AppServices, token: VerifiedToken, req: Request) -> Response {
    let Some(_slot) = rate::in_flight().enter(&token.id) else {
        let mut res = StatusCode::TOO_MANY_REQUESTS.into_response();
        res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return res;
    };
    if !rate::global().take(&token.id) {
        let mut res = StatusCode::TOO_MANY_REQUESTS.into_response();
        res.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        return res;
    }
    let base = services.config.base_path.as_deref().unwrap_or_default().trim_end_matches('/').to_string();
    let path = req.uri().path().to_string();
    let Some(target) = target(&path, &token.login) else { return StatusCode::NOT_FOUND.into_response() };
    let ctx = Ctx { services, login: token.login.clone(), user_hash: token.user_hash.clone(), base, token: token.clone() };
    let method = req.method().as_str().to_string();
    let sched_box = |c: &str| match c {
        INBOX => Some(SchedBox::Inbox),
        OUTBOX => Some(SchedBox::Outbox),
        _ => None,
    };
    let result = match (method.as_str(), &target) {
        ("POST", Target::Coll(c)) if c == OUTBOX => ctx.outbox_post(req).await,
        ("PROPFIND", Target::Coll(c)) if sched_box(c).is_some() => ctx.propfind_box(sched_box(c).unwrap_or(SchedBox::Inbox), req).await,
        ("REPORT", Target::Coll(c)) if sched_box(c).is_some() => ctx.report_box(c).await,
        ("PROPFIND", _) => ctx.propfind(&target, req).await,
        ("PROPPATCH", Target::Coll(c)) => ctx.proppatch(c, req).await,
        ("REPORT", Target::Coll(c)) => ctx.report(c, req).await,
        ("REPORT", _) => Err(Fail::cond(StatusCode::FORBIDDEN, false, "supported-report", None)),
        ("GET" | "HEAD", Target::Resource(c, n)) => ctx.get(c, n, method == "HEAD").await,
        ("PUT", Target::Resource(c, n)) => ctx.put(c, n, req).await,
        ("DELETE", Target::Resource(c, n)) => ctx.delete(c, n, req.headers()).await,
        ("DELETE", Target::Coll(c)) => ctx.delete_coll(c).await,
        ("MKCALENDAR" | "MKCOL", Target::Coll(c)) => ctx.mkcalendar(c, method == "MKCOL", req).await,
        ("GET" | "HEAD" | "PROPPATCH" | "DELETE" | "PUT" | "MKCALENDAR" | "MKCOL", _) => Err(Fail::new(StatusCode::FORBIDDEN)),
        _ => {
            let mut r = StatusCode::METHOD_NOT_ALLOWED.into_response();
            r.headers_mut().insert(header::ALLOW, HeaderValue::from_static(ALLOW));
            Ok(r)
        }
    };
    result.unwrap_or_else(Fail::into_response)
}

impl Ctx {
    /// Runs `f` on the database holding collection `name` (the user's own,
    /// or the owner's of a calendar shared with them, read again now).
    async fn with_coll<T: Send + 'static>(
        &self,
        name: &str,
        f: impl FnOnce(&Connection, &Coll) -> Result<T, Fail> + Send + 'static,
    ) -> Result<(Coll, T), Fail> {
        if let Some(share) = name.strip_prefix(SHARED) {
            let (_, out) = sharing::on_shared_calendar(&self.env(), &self.user_hash, share, move |c, s| {
                let coll = shared_coll(c, s)?;
                Ok(f(c, &coll).map(|t| (coll, t)))
            })
            .await
            .map_err(share_fail)?;
            return out;
        }
        let writers = sharing::writers_of(&self.env(), &self.user_hash).await.map_err(share_fail)?;
        let (uid, login, hash) = (name.to_string(), self.login.clone(), self.user_hash.clone());
        crate::db::pool::with_user_db(&self.services.db_pool_manager, &self.user_hash, move |c| {
            let Some(coll) = own_coll(c, &uid, &login, &hash, &writers)? else { return Ok(Err(Fail::not_found())) };
            Ok(f(c, &coll).map(|t| (coll, t)))
        })
        .await
        .map_err(Fail::internal)?
    }

    /// Every collection of the home: own calendars, then shared ones.
    async fn collections(&self) -> Result<Vec<Coll>, Fail> {
        let writers = sharing::writers_of(&self.env(), &self.user_hash).await.map_err(share_fail)?;
        let (login, hash) = (self.login.clone(), self.user_hash.clone());
        let mut out = crate::db::pool::with_user_db(&self.services.db_pool_manager, &self.user_hash, move |c| {
            let uids: Vec<String> = crate::db::calendars::list(c).map_err(|e| e.to_string())?.into_iter().map(|cal| cal.uid).collect();
            let mut out = Vec::new();
            for uid in uids {
                out.extend(own_coll(c, &uid, &login, &hash, &writers)?);
            }
            Ok(out)
        })
        .await
        .map_err(Fail::internal)?;
        let shared = sharing::shared_for_dav(&self.env(), &self.user_hash).await.map_err(share_fail)?;
        for (i, s) in shared.into_iter().enumerate() {
            match self.with_coll(&format!("{SHARED}{}", s.share.id), |_, _| Ok(())).await {
                Ok((mut coll, ())) => {
                    coll.order = 1000 + i as i64;
                    out.push(coll);
                }
                Err(e) if e.status == StatusCode::NOT_FOUND => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    /// Tell open Rave windows (the owner's and members') that a calendar changed.
    async fn changed(&self, coll: &Coll, removed: bool) {
        let (changed, gone) = if removed { (vec![], vec![coll.cal_id]) } else { (vec![coll.cal_id], vec![]) };
        sharing::changed(&self.env(), &self.services.event_bus, &coll.owner_hash, &changed, &gone).await;
    }

    // -----------------------------------------------------------------------
    // PROPFIND
    // -----------------------------------------------------------------------

    async fn propfind(&self, target: &Target, req: Request) -> Res {
        let d = depth(req.headers())?;
        let body = read_body(req.into_body(), MAX_XML).await?;
        let wanted = wx::propfind(&body).map_err(|_| Fail::new(StatusCode::BAD_REQUEST))?;
        let finite = || {
            if d == Depth::Infinity { Err(Fail::cond(StatusCode::FORBIDDEN, false, "propfind-finite-depth", None)) } else { Ok(()) }
        };
        let mut responses = Vec::new();
        match target {
            Target::Principal => responses.push(self.response(self.principal(), &Kind::Principal, &wanted)),
            Target::Home => {
                finite()?;
                responses.push(self.response(self.home(), &Kind::Home, &wanted));
                if d == Depth::One {
                    for c in self.collections().await? {
                        responses.push(self.response(self.coll_href(&c.name), &Kind::Coll(&c), &wanted));
                    }
                }
            }
            Target::Coll(name) => {
                finite()?;
                let one = d == Depth::One;
                let data = wants_data(&wanted);
                let (coll, items) = self
                    .with_coll(name, move |c, coll| {
                        if !one {
                            return Ok(Vec::new());
                        }
                        let list = store::list(c, coll.cal_id).map_err(Fail::internal)?;
                        let mut budget = Budget::default();
                        list.into_iter()
                            .map(|r| {
                                let body = if data { render(c, coll, &r.master_id)? } else { None };
                                if !budget.spend(body.as_deref()) {
                                    return Err(too_much());
                                }
                                Ok((r, body))
                            })
                            .collect::<Result<Vec<_>, Fail>>()
                    })
                    .await?;
                responses.push(self.response(self.coll_href(&coll.name), &Kind::Coll(&coll), &wanted));
                for (r, body) in &items {
                    let kind = Kind::Resource { etag: &r.etag, data: body.as_deref() };
                    responses.push(self.response(self.res_href(&coll.name, &r.name), &kind, &wanted));
                }
            }
            Target::Resource(coll, name) => {
                let (n, data) = (name.clone(), wants_data(&wanted));
                let (coll, (r, body)) = self
                    .with_coll(coll, move |c, coll| {
                        let r = store::find(c, coll.cal_id, &n).map_err(Fail::internal)?.ok_or_else(Fail::not_found)?;
                        let body = if data { render(c, coll, &r.master_id)? } else { None };
                        Ok((r, body))
                    })
                    .await?;
                let kind = Kind::Resource { etag: &r.etag, data: body.as_deref() };
                responses.push(self.response(self.res_href(&coll.name, &r.name), &kind, &wanted));
            }
        }
        Ok(multistatus(write_all(&responses, "")))
    }

    // -----------------------------------------------------------------------
    // GET, PUT, DELETE
    // -----------------------------------------------------------------------

    async fn get(&self, coll: &str, name: &str, head: bool) -> Res {
        let n = name.to_string();
        let (_, (etag, body)) = self
            .with_coll(coll, move |c, coll| {
                let r = store::find(c, coll.cal_id, &n).map_err(Fail::internal)?.ok_or_else(Fail::not_found)?;
                let body = render(c, coll, &r.master_id)?.ok_or_else(|| Fail::internal("an event could not be written as iCalendar"))?;
                Ok((r.etag, body))
            })
            .await?;
        let len = body.len();
        let mut res = if head { StatusCode::OK.into_response() } else { (StatusCode::OK, body).into_response() };
        let h = res.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ical_map::CONTENT_TYPE));
        if head {
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        }
        if let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\"")) {
            h.insert(header::ETAG, v);
        }
        Ok(res)
    }

    async fn put(&self, coll: &str, name: &str, req: Request) -> Res {
        // A name is written into the href of every multistatus: no control characters.
        if name.len() > 255 || name.starts_with('.') || name.chars().any(|c| c.is_control() || !ical_map::xml_char(c)) {
            return Err(Fail::new(StatusCode::FORBIDDEN));
        }
        let headers = req.headers().clone();
        let body = read_body(req.into_body(), ical_map::MAX_OBJECT_BYTES).await?;
        let sent = String::from_utf8(body).map_err(|_| Fail::cond(StatusCode::FORBIDDEN, true, Refusal::NotCalendar.condition(), None))?;
        // Control characters (text pasted from a word processor) would break
        // the XML of every REPORT carrying the object: kept as spaces. The
        // client gets no ETag then, so it fetches what was stored.
        let text = ical_map::xml_clean(&sent).into_owned();
        let (_, projected) = ical_map::project(&text).map_err(|r| Fail::cond(StatusCode::FORBIDDEN, true, r.condition(), None))?;
        let matches = if_match(&headers);
        let none_match = header(&headers, "if-none-match").is_some_and(|v| v == "*");
        let (n, actor, me) = (name.to_string(), self.login.clone(), self.coll_href(coll));
        let raw = text.clone();
        let (coll, done) = self
            .with_coll(coll, move |c, coll| {
                if !coll.writable() {
                    return Err(Fail::read_only());
                }
                // One write transaction from the precondition check to the
                // write: two PUTs with the same If-Match cannot both succeed.
                let tx = crate::db::write_tx(c).map_err(Fail::internal)?;
                let c: &Connection = &tx;
                let existing = store::find(c, coll.cal_id, &n).map_err(Fail::internal)?;
                check_preconditions(existing.as_ref().map(|r| r.etag.as_str()), matches.as_deref(), none_match)?;
                if let Some(other) = store::name_of_uid(c, coll.cal_id, &projected.uid).map_err(Fail::internal)?
                    && other != n
                {
                    return Err(Fail::cond(StatusCode::FORBIDDEN, true, "no-uid-conflict", Some(&format!("{me}{}", enc(&other)))));
                }
                let before_event = match (&existing, coll.access) {
                    (Some(r), Access::Read | Access::Write) => crate::calendar::scheduling::own::load_master(c, &r.master_id).map_err(Fail::internal)?,
                    _ => None,
                };
                let before = match &existing {
                    Some(r) => {
                        let loaded = store::load(c, coll.cal_id, &r.master_id).map_err(Fail::internal)?.ok_or_else(Fail::not_found)?;
                        if loaded.master.uid.as_deref() != Some(projected.uid.as_str()) {
                            return Err(Fail::cond(StatusCode::FORBIDDEN, true, "no-uid-conflict", Some(&format!("{me}{}", enc(&n)))));
                        }
                        organizer_check(&loaded, &projected, &actor, &coll.organizers)?;
                        loaded.render(&coll.organizers)
                    }
                    None => {
                        if store::count(c, coll.cal_id).map_err(Fail::internal)? >= store::MAX_RESOURCES {
                            return Err(Fail::new(StatusCode::INSUFFICIENT_STORAGE));
                        }
                        None
                    }
                };
                // The calendar's objects stay within their budget (a change that does not grow one always goes).
                let held = match &existing {
                    Some(r) => store::object_bytes(c, &r.master_id).map_err(Fail::internal)?,
                    None => 0,
                };
                let grows = raw.len() as i64 - held;
                if grows > 0 && store::stored_bytes(c, coll.cal_id).map_err(Fail::internal)? + grows > store::MAX_CALENDAR_BYTES {
                    return Err(Fail::cond(StatusCode::INSUFFICIENT_STORAGE, false, "quota-not-exceeded", None));
                }
                let colors = match &existing {
                    Some(r) => store::override_colors(c, &r.master_id).map_err(Fail::internal)?,
                    None => Vec::new(),
                };
                let id = store::put(c, coll.cal_id, existing.as_ref().map(|r| r.master_id.as_str()), &n, &projected, &raw, &actor).map_err(Fail::internal)?;
                store::restore_override_colors(c, &id, &colors).map_err(Fail::internal)?;
                if let Some(b) = before.as_deref() {
                    store::keep_answers(c, &id, b, &raw).map_err(Fail::internal)?;
                }
                let after = render(c, coll, &id)?;
                let etag = store::find(c, coll.cal_id, &n).map_err(Fail::internal)?.map(|r| r.etag).unwrap_or_default();
                tx.commit().map_err(Fail::internal)?;
                Ok((existing.is_none(), etag, before, after, id, before_event))
            })
            .await?;
        let (created, etag, before, after, id, before_event) = done;
        let same = after.as_deref() == Some(sent.as_str());
        let rewritten = sched::on_event_changed(
            &self.services,
            &self.token,
            sched::Change { place: self.place(&coll), owner_hash: coll.owner_hash.clone(), master_id: id, before, after, before_event, quiet: false },
        )
        .await;
        self.changed(&coll, false).await;
        let mut res = if created { StatusCode::CREATED } else { StatusCode::NO_CONTENT }.into_response();
        // A strong ETag only when the stored object is what was sent (else the client fetches it).
        if same
            && !rewritten
            && let Ok(v) = HeaderValue::from_str(&format!("\"{etag}\""))
        {
            res.headers_mut().insert(header::ETAG, v);
        }
        Ok(res)
    }

    async fn delete(&self, coll: &str, name: &str, headers: &HeaderMap) -> Res {
        let matches = if_match(headers);
        let quiet = header(headers, "schedule-reply").is_some_and(|v| v.eq_ignore_ascii_case("F"));
        let (n, actor) = (name.to_string(), self.login.clone());
        let (coll, before) = self
            .with_coll(coll, move |c, coll| {
                if !coll.writable() {
                    return Err(Fail::read_only());
                }
                // The precondition is checked in the transaction that deletes.
                let tx = crate::db::write_tx(c).map_err(Fail::internal)?;
                let c: &Connection = &tx;
                let r = store::find(c, coll.cal_id, &n).map_err(Fail::internal)?.ok_or_else(Fail::not_found)?;
                check_preconditions(Some(&r.etag), matches.as_deref(), false)?;
                let loaded = store::load(c, coll.cal_id, &r.master_id).map_err(Fail::internal)?.ok_or_else(Fail::not_found)?;
                sharing::check_organizer(&loaded.master, None, &actor, &coll.organizers).map_err(organizer_fail)?;
                let before = loaded.render(&coll.organizers);
                let before_event = match coll.access {
                    Access::Own => None,
                    Access::Read | Access::Write => crate::calendar::scheduling::own::load_master(c, &r.master_id).map_err(Fail::internal)?,
                };
                store::delete(c, coll.cal_id, &r.master_id).map_err(Fail::internal)?;
                tx.commit().map_err(Fail::internal)?;
                Ok((before, r.master_id, before_event))
            })
            .await?;
        let (before, id, before_event) = before;
        self.changed(&coll, false).await;
        sched::on_event_changed(
            &self.services,
            &self.token,
            sched::Change { place: self.place(&coll), owner_hash: coll.owner_hash.clone(), master_id: id, before, after: None, before_event, quiet },
        )
        .await;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    // -----------------------------------------------------------------------
    // Collections: MKCALENDAR, DELETE, PROPPATCH
    // -----------------------------------------------------------------------

    async fn mkcalendar(&self, name: &str, mkcol: bool, req: Request) -> Res {
        let body = read_body(req.into_body(), MAX_XML).await?;
        let (props, calendar) = xml::mkcalendar(&body).map_err(|_| Fail::new(StatusCode::BAD_REQUEST))?;
        if mkcol && !calendar {
            // Only calendars can be made here (RFC 5689 valid-resourcetype).
            return Err(Fail::cond(StatusCode::FORBIDDEN, false, "valid-resourcetype", None));
        }
        if name.to_ascii_lowercase().starts_with(SHARED) && self.with_coll(name, |_, _| Ok(())).await.is_ok() {
            return Err(Fail::new(StatusCode::METHOD_NOT_ALLOWED));
        }
        if !new_coll_name_ok(name) {
            return Err(Fail::new(StatusCode::FORBIDDEN));
        }
        let value = |n: &Name| props.iter().find(|p| p.name == *n).and_then(|p| p.value.clone());
        let display = value(&Name::dav("displayname")).map(|d| ical_map_clip(&d)).filter(|d| !d.is_empty()).unwrap_or_else(|| "Calendar".to_string());
        let color = value(&xml::name(APPLE, "calendar-color")).and_then(|c| palette_color(&c)).unwrap_or("blue");
        let uid = name.to_string();
        let made = crate::db::pool::with_user_db(&self.services.db_pool_manager, &self.user_hash, move |c| {
            Ok(crate::db::calendars::create_as(c, Some(&uid), &display, color))
        })
        .await
        .map_err(Fail::internal)?;
        let cal = match made {
            Ok(cal) => cal,
            Err(crate::db::calendars::CalendarsError::Exists) => return Err(Fail::new(StatusCode::METHOD_NOT_ALLOWED)),
            Err(crate::db::calendars::CalendarsError::Limit) => return Err(Fail::new(StatusCode::INSUFFICIENT_STORAGE)),
            Err(e) => return Err(Fail::internal(e)),
        };
        sharing::changed(&self.env(), &self.services.event_bus, &self.user_hash, &[cal.id], &[]).await;
        let mut res = StatusCode::CREATED.into_response();
        if let Ok(v) = HeaderValue::from_str(&self.coll_href(name)) {
            res.headers_mut().insert(header::LOCATION, v);
        }
        Ok(res)
    }

    async fn delete_coll(&self, name: &str) -> Res {
        let (coll, ()) = self.with_coll(name, |_, _| Ok(())).await?;
        if coll.access != Access::Own || coll.is_default {
            return Err(Fail::new(StatusCode::FORBIDDEN));
        }
        let env = self.env();
        sharing::calendar_deleted(&env, &self.services.event_bus, &self.user_hash, &self.login, coll.cal_id).await.map_err(share_fail)?;
        let id = coll.cal_id;
        crate::db::pool::with_user_db(&self.services.db_pool_manager, &self.user_hash, move |c| Ok(crate::db::calendars::delete(c, id)))
            .await
            .map_err(Fail::internal)?
            .map_err(|e| match e {
                crate::db::calendars::CalendarsError::NotFound => Fail::not_found(),
                crate::db::calendars::CalendarsError::IsDefault => Fail::new(StatusCode::FORBIDDEN),
                e => Fail::internal(e),
            })?;
        self.changed(&coll, true).await;
        Ok(StatusCode::NO_CONTENT.into_response())
    }

    async fn proppatch(&self, name: &str, req: Request) -> Res {
        let body = read_body(req.into_body(), MAX_XML).await?;
        let props = xml::proppatch(&body).map_err(|_| Fail::new(StatusCode::BAD_REQUEST))?;
        let (coll, ()) = self.with_coll(name, |_, _| Ok(())).await?;
        let own = coll.access == Access::Own;
        // What each property does: stored, accepted without being kept, or refused.
        let mut change = crate::db::calendars::CalendarChange::default();
        let mut member_color: Option<Option<String>> = None;
        let (mut ok, mut refused) = (Vec::new(), Vec::new());
        for p in &props {
            let n = &p.name;
            let verdict = match (n.ns.as_str(), n.local.as_str(), &p.value) {
                ("DAV:", "displayname", Some(v)) if own && !v.trim().is_empty() => {
                    change.name = Some(ical_map_clip(v));
                    true
                }
                (APPLE, "calendar-color", Some(v)) => match palette_color(v) {
                    Some(c) if own => {
                        change.color = Some(c.to_string());
                        true
                    }
                    Some(c) => {
                        member_color = Some(Some(c.to_string()));
                        true
                    }
                    None => false,
                },
                (APPLE, "calendar-color", None) => {
                    if !own {
                        member_color = Some(None);
                    }
                    true
                }
                (APPLE, "calendar-order", Some(v)) => match v.trim().parse::<i64>() {
                    Ok(o) => {
                        if own {
                            change.position = Some(o);
                        }
                        true
                    }
                    Err(_) => false,
                },
                ("DAV:", _, _) => false,
                // Other properties (descriptions, time zones, clients' own) are not kept.
                _ => true,
            };
            if verdict { ok.push(n.clone()) } else { refused.push(n.clone()) }
        }
        let mut r = wx::Response { href: self.coll_href(&coll.name), found: Vec::new(), missing: Vec::new(), other: Vec::new() };
        if !refused.is_empty() {
            r.other.push(("HTTP/1.1 403 Forbidden", refused));
            if !ok.is_empty() {
                r.other.push(("HTTP/1.1 424 Failed Dependency", ok));
            }
            return Ok(multistatus(write_all(&[r], "")));
        }
        if own && (change.name.is_some() || change.color.is_some() || change.position.is_some()) {
            let id = coll.cal_id;
            crate::db::pool::with_user_db(&self.services.db_pool_manager, &self.user_hash, move |c| Ok(crate::db::calendars::update(c, id, &change)))
                .await
                .map_err(Fail::internal)?
                .map_err(|e| match e {
                    crate::db::calendars::CalendarsError::NotFound => Fail::not_found(),
                    e => Fail::internal(e),
                })?;
            self.changed(&coll, false).await;
        }
        if let (Some(color), Some(share)) = (member_color, coll.name.strip_prefix(SHARED)) {
            let view = sharing::ViewChange { color: Some(color), reminder: None };
            sharing::set_member_view(&self.env(), &self.user_hash, share, view).await.map_err(share_fail)?;
            self.services
                .event_bus
                .publish(&self.user_hash, crate::realtime::events::MailEvent::CalendarChanged { calendars: vec![sharing::quick_key(share)], removed: Vec::new() })
                .await;
        }
        r.other.push(("HTTP/1.1 200 OK", ok));
        Ok(multistatus(write_all(&[r], "")))
    }

    // -----------------------------------------------------------------------
    // REPORT
    // -----------------------------------------------------------------------

    async fn report(&self, name: &str, req: Request) -> Res {
        let body = read_body(req.into_body(), MAX_XML).await?;
        let report = xml::report(&body).map_err(|e| match e {
            xml::BadXml::Invalid => Fail::new(StatusCode::BAD_REQUEST),
            xml::BadXml::UnsupportedFilter => Fail::cond(StatusCode::FORBIDDEN, true, "supported-filter", None),
        })?;
        // The hidden free/busy collection answers this one report only.
        if name.starts_with(FREEBUSY) && !matches!(report, xml::Report::FreeBusy { .. }) {
            return Err(Fail::cond(StatusCode::FORBIDDEN, false, "supported-report", None));
        }
        match report {
            xml::Report::FreeBusy { start, end } => self.free_busy(name, start, end).await,
            xml::Report::Multiget { props, hrefs } => self.multiget(name, props, hrefs).await,
            xml::Report::Query { props, filter } => self.query(name, props, filter).await,
            xml::Report::Sync { props, token, limit } => self.sync(name, props, token, limit).await,
            xml::Report::Other => Err(Fail::cond(StatusCode::FORBIDDEN, false, "supported-report", None)),
        }
    }

    fn resource_responses(&self, coll: &Coll, items: &[(store::Resource, Option<String>)], props: &Propfind) -> Vec<wx::Response> {
        items
            .iter()
            .map(|(r, body)| self.response(self.res_href(&coll.name, &r.name), &Kind::Resource { etag: &r.etag, data: body.as_deref() }, props))
            .collect()
    }

    async fn multiget(&self, name: &str, props: Propfind, hrefs: Vec<String>) -> Res {
        // Each href as the resource name it names in this collection (else 404).
        let mine = |h: &str| -> Option<String> {
            let path = crate::webdav::path::local_path(h, &self.base)?;
            match target(path, &self.login)? {
                Target::Resource(c, n) if c == name => Some(n),
                _ => None,
            }
        };
        let wanted: Vec<(String, Option<String>)> = hrefs.iter().map(|h| (h.clone(), mine(h))).collect();
        let names: Vec<String> = wanted.iter().filter_map(|(_, n)| n.clone()).collect();
        let data = wants_data(&props);
        let (coll, found) = self
            .with_coll(name, move |c, coll| {
                let by_name: HashMap<String, store::Resource> = store::list(c, coll.cal_id).map_err(Fail::internal)?.into_iter().map(|r| (r.name.clone(), r)).collect();
                let mut out = HashMap::new();
                let mut budget = Budget::default();
                for n in names {
                    if let Some(r) = by_name.get(&n)
                        && !out.contains_key(&n)
                    {
                        let body = if data { render(c, coll, &r.master_id)? } else { None };
                        if !budget.spend(body.as_deref()) {
                            return Err(too_much());
                        }
                        out.insert(n, (r.clone(), body));
                    }
                }
                Ok(out)
            })
            .await?;
        let mut responses = Vec::new();
        let mut missing = String::new();
        let mut done: HashSet<String> = HashSet::new();
        for (href, n) in wanted {
            match n.as_ref().and_then(|n| found.get(n)) {
                Some((r, body)) if done.insert(r.name.clone()) => {
                    responses.push(self.response(self.res_href(&coll.name, &r.name), &Kind::Resource { etag: &r.etag, data: body.as_deref() }, &props));
                }
                Some(_) => {}
                None => missing.push_str(&status_response(&href, "404 Not Found")),
            }
        }
        Ok(multistatus(write_all(&responses, &missing)))
    }

    async fn query(&self, name: &str, props: Propfind, filter: xml::Filter) -> Res {
        let data = wants_data(&props);
        let (coll, items) = self
            .with_coll(name, move |c, coll| {
                if filter.nothing {
                    return Ok(Vec::new());
                }
                let in_range = match filter.range {
                    None => None,
                    Some((start, end)) => {
                        let (lo, hi) = query_window(start, end);
                        let deadline = std::time::Instant::now() + range::MAX_QUERY_TIME;
                        Some(range::masters_in(c, coll.cal_id, &lo, &hi, deadline).map_err(Fail::internal)?)
                    }
                };
                let mut out = Vec::new();
                let mut budget = Budget::default();
                for r in store::list(c, coll.cal_id).map_err(Fail::internal)? {
                    if in_range.as_ref().is_some_and(|s| !s.contains(&r.master_id)) || filter.uid.as_ref().is_some_and(|u| !u.matches(&r.uid)) {
                        continue;
                    }
                    let body = if data { render(c, coll, &r.master_id)? } else { None };
                    if !budget.spend(body.as_deref()) {
                        return Err(too_much());
                    }
                    out.push((r, body));
                }
                Ok(out)
            })
            .await?;
        Ok(multistatus(write_all(&self.resource_responses(&coll, &items, &props), "")))
    }

    async fn sync(&self, name: &str, props: Propfind, token: String, limit: Option<usize>) -> Res {
        let data = wants_data(&props);
        let given: Option<i64> = if token.is_empty() {
            None
        } else {
            let seq = token
                .strip_prefix(TOKEN_PREFIX)
                .and_then(|t| t.split_once('/'))
                .filter(|(c, _)| *c == name)
                .and_then(|(_, n)| n.parse::<i64>().ok())
                .filter(|n| *n >= 0);
            Some(seq.ok_or_else(|| Fail::cond(StatusCode::FORBIDDEN, false, "valid-sync-token", None))?)
        };
        let (coll, (items, gone, next, truncated)) = self
            .with_coll(name, move |c, coll| {
                let top = coll.ctag.max(coll.pruned);
                let all = store::list(c, coll.cal_id).map_err(Fail::internal)?;
                let mut budget = Budget::default();
                let Some(since) = given else {
                    if limit.is_some_and(|l| l < all.len()) {
                        return Err(Fail::cond(StatusCode::INSUFFICIENT_STORAGE, false, "number-of-matches-within-limits", None));
                    }
                    if !data {
                        return Ok((all.into_iter().map(|r| (r, None)).collect(), Vec::new(), top, false));
                    }
                    return first_sync(c, coll, all, top).map(|(items, next)| (items, Vec::new(), next, next != top));
                };
                if since < coll.pruned || since > top {
                    return Err(Fail::cond(StatusCode::FORBIDDEN, false, "valid-sync-token", None));
                }
                let mut changes = store::changes_since(c, coll.cal_id, since).map_err(Fail::internal)?;
                let mut next = top;
                let mut truncated = false;
                if let Some(l) = limit.filter(|l| *l < changes.len()) {
                    changes.truncate(l.max(1));
                    next = changes.last().map_or(since, |(_, s)| *s);
                    truncated = true;
                }
                let by_name: HashMap<String, store::Resource> = all.into_iter().map(|r| (r.name.clone(), r)).collect();
                let (mut items, mut gone) = (Vec::new(), Vec::new());
                let mut last = since;
                for (href, seq) in changes {
                    match by_name.get(&href) {
                        Some(r) => {
                            let body = if data { render(c, coll, &r.master_id)? } else { None };
                            // Past the budget: cut here, the rest from the next request (one object at least).
                            if !budget.spend(body.as_deref()) && !(items.is_empty() && gone.is_empty()) {
                                next = last;
                                truncated = true;
                                break;
                            }
                            items.push((r.clone(), body));
                        }
                        None => gone.push(href),
                    }
                    last = seq;
                }
                Ok((items, gone, next, truncated))
            })
            .await?;
        let mut extra = String::new();
        for g in gone {
            extra.push_str(&status_response(&self.res_href(&coll.name, &g), "404 Not Found"));
        }
        if truncated {
            extra.push_str(&format!(
                "<D:response><D:href>{}</D:href><D:status>HTTP/1.1 507 Insufficient Storage</D:status><D:error><D:number-of-matches-within-limits/></D:error></D:response>",
                escape(&self.coll_href(&coll.name))
            ));
        }
        extra.push_str(&format!("<D:sync-token>{}</D:sync-token>", escape(&format!("{TOKEN_PREFIX}{}/{next}", coll.name))));
        Ok(multistatus(write_all(&self.resource_responses(&coll, &items, &props), &extra)))
    }
}

// ---------------------------------------------------------------------------
// Free/busy (#20) and the scheduling inbox and outbox
// ---------------------------------------------------------------------------

/// A free/busy answer (`text/calendar`).
fn calendar_response(body: String) -> Response {
    let mut res = (StatusCode::OK, body).into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(ical_map::CONTENT_TYPE));
    res
}

/// The range asked about as instants (an open end: [`freebusy::MAX_RANGE_DAYS`]
/// from the other), cut to [`freebusy::MAX_RANGE_DAYS`].
///
/// [`freebusy::MAX_RANGE_DAYS`]: crate::calendar::freebusy::MAX_RANGE_DAYS
fn busy_range(
    start: Option<chrono::NaiveDateTime>,
    end: Option<chrono::NaiveDateTime>,
) -> Result<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>), Fail> {
    use crate::calendar::freebusy::{MAX_RANGE_DAYS, clamp_range};
    let span = chrono::Duration::days(MAX_RANGE_DAYS);
    let (from, to) = match (start, end) {
        (Some(s), Some(e)) => (s, e),
        (Some(s), None) => (s, s + span),
        (None, Some(e)) => (e - span, e),
        (None, None) => return Err(Fail::new(StatusCode::BAD_REQUEST)),
    };
    clamp_range(from.and_utc(), to.and_utc()).ok_or_else(|| Fail::new(StatusCode::BAD_REQUEST))
}

impl Ctx {
    /// PROPFIND of the scheduling inbox or outbox (the collection only: the
    /// inbox never holds anything, as Rave schedules by mail itself).
    async fn propfind_box(&self, b: SchedBox, req: Request) -> Res {
        if depth(req.headers())? == Depth::Infinity {
            return Err(Fail::cond(StatusCode::FORBIDDEN, false, "propfind-finite-depth", None));
        }
        let body = read_body(req.into_body(), MAX_XML).await?;
        let wanted = wx::propfind(&body).map_err(|_| Fail::new(StatusCode::BAD_REQUEST))?;
        Ok(multistatus(write_all(&[self.response(self.box_href(b), &Kind::Box(b), &wanted)], "")))
    }

    /// Any REPORT of the inbox or outbox: nothing in them.
    async fn report_box(&self, name: &str) -> Res {
        Ok(multistatus(write_all(&[], &format!("<D:sync-token>{}</D:sync-token>", escape(&format!("{TOKEN_PREFIX}{name}/0"))))))
    }

    /// `free-busy-query` (RFC 4791 §7.10) on a calendar: one VFREEBUSY of
    /// its busy time. Own calendars and read/write shares through the
    /// collection; `fb-{share}` through `sharing::busy_of_share`, which lets
    /// nothing but busy periods out of the owner's database.
    async fn free_busy(&self, name: &str, start: Option<chrono::NaiveDateTime>, end: Option<chrono::NaiveDateTime>) -> Res {
        let (from, to) = busy_range(start, end)?;
        let periods = match name.strip_prefix(FREEBUSY) {
            Some(share) => sharing::busy_of_share(&self.env(), &self.user_hash, share, from, to).await.map_err(share_fail)?,
            None => {
                self.with_coll(name, move |c, coll| crate::calendar::freebusy::busy_in(c, &[coll.cal_id], from, to).map_err(Fail::internal))
                    .await?
                    .1
            }
        };
        Ok(calendar_response(crate::calendar::freebusy::vfreebusy(&periods, from, to, None, &[])))
    }

    /// The user's own busy time: all their calendars.
    async fn own_busy(&self, from: chrono::DateTime<chrono::Utc>, to: chrono::DateTime<chrono::Utc>) -> Result<Vec<crate::calendar::freebusy::Period>, Fail> {
        crate::db::pool::with_user_db(&self.services.db_pool_manager, &self.user_hash, move |c| {
            let ids: Vec<i64> = crate::db::calendars::list(c).map_err(|e| e.to_string())?.into_iter().map(|cal| cal.id).collect();
            crate::calendar::freebusy::busy_in(c, &ids, from, to)
        })
        .await
        .map_err(Fail::internal)
    }

    /// A VFREEBUSY REQUEST POSTed to the outbox (RFC 6638 §5; iOS asks this
    /// for *Availability* when adding guests). The ORGANIZER must be the
    /// user. Each ATTENDEE gets 2.0 with their busy time when it is the user
    /// or a login that shares at least one calendar with the user (all of
    /// those calendars, any role); anyone else 3.7, the same as an address
    /// that is not on this server. Other iTIP POSTs are refused: Rave
    /// schedules events itself (`calendar-auto-schedule`).
    async fn outbox_post(&self, req: Request) -> Res {
        use crate::calendar::ical_edit::Ical;
        let invalid = || Fail::cond(StatusCode::FORBIDDEN, true, "valid-calendar-data", None);
        let body = read_body(req.into_body(), MAX_XML).await?;
        let text = String::from_utf8(body).map_err(|_| invalid())?;
        let cal = Ical::parse(&text).ok_or_else(invalid)?;
        let Some(fb) = cal.components().find(|c| c.kind() == "VFREEBUSY") else {
            return Err(Fail::cond(StatusCode::FORBIDDEN, true, "supported-calendar-component", None));
        };
        let request = text.lines().any(|l| l.trim().eq_ignore_ascii_case("METHOD:REQUEST"));
        if !request {
            return Err(invalid());
        }
        let organizer = fb.value("ORGANIZER").map(ical_map::address).unwrap_or_default();
        if !organizer.eq_ignore_ascii_case(self.login.trim()) {
            return Err(Fail::cond(StatusCode::FORBIDDEN, true, "organizer-allowed", None));
        }
        let at = |name: &str| fb.get(name).and_then(|l| cal.dt(l)).map(|d| d.dt.instant());
        let (from, to) = busy_range(Some(at("DTSTART").ok_or_else(invalid)?), Some(at("DTEND").ok_or_else(invalid)?))?;
        let mut attendees: Vec<String> = Vec::new();
        for a in fb.get_all("ATTENDEE").into_iter().map(|l| ical_map::address(l.value())) {
            if !a.is_empty() && !attendees.contains(&a) {
                attendees.push(a);
            }
        }
        if attendees.is_empty() {
            return Err(invalid());
        }
        if attendees.len() > MAX_FREEBUSY_ATTENDEES {
            return Err(Fail::new(StatusCode::FORBIDDEN));
        }
        let uid = fb.value("UID").map(|u| u.trim().to_string()).filter(|u| !u.is_empty() && !u.contains(['\r', '\n']));
        let mut out = format!("{}<C:schedule-response xmlns:D=\"DAV:\" xmlns:C=\"{CALDAV}\">", wx::HEAD);
        for a in attendees {
            let periods = if a.eq_ignore_ascii_case(self.login.trim()) {
                Some(self.own_busy(from, to).await?)
            } else {
                sharing::busy_of_owner(&self.env(), &self.user_hash, &a, from, to).await.map_err(share_fail)?
            };
            out.push_str(&format!("<C:response><C:recipient><D:href>{}</D:href></C:recipient>", escape(&format!("mailto:{a}"))));
            match periods {
                Some(p) => {
                    let mut extra = vec![format!("ORGANIZER:mailto:{}", self.login.trim()), format!("ATTENDEE:mailto:{a}")];
                    if let Some(u) = &uid {
                        extra.push(format!("UID:{u}"));
                    }
                    let reply = crate::calendar::freebusy::vfreebusy(&p, from, to, Some("REPLY"), &extra);
                    out.push_str(&format!("<C:request-status>2.0;Success</C:request-status><C:calendar-data>{}</C:calendar-data>", escape(&ical_map::xml_clean(&reply))));
                }
                None => out.push_str("<C:request-status>3.7;Invalid calendar user</C:request-status>"),
            }
            out.push_str("</C:response>");
        }
        out.push_str("</C:schedule-response>");
        let mut res = (StatusCode::OK, out).into_response();
        res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/xml; charset=utf-8"));
        Ok(res)
    }
}

/// A display name for a calendar (the calendars table's limit).
fn ical_map_clip(s: &str) -> String {
    crate::calendar::ics::clip_chars(s.trim(), crate::db::calendars::MAX_NAME)
}

/// The stored-time strings a query's time-range is looked for in. Stored
/// times are compared as text, floating ones on the owner's clock: a day
/// either side, never too few. An open end is the last year an event may
/// be stored in (the search stops at a series' first occurrence, so a wide
/// range costs no more than a narrow one); an open start the first.
fn query_window(start: Option<chrono::NaiveDateTime>, end: Option<chrono::NaiveDateTime>) -> (String, String) {
    let fmt = |t: chrono::NaiveDateTime| t.format("%Y-%m-%dT%H:%M:%S").to_string();
    let (first, last) = ("1900-01-01T00:00:00", "2200-12-31T23:59:59");
    let lo = start.map_or(first.to_string(), |s| fmt(s - chrono::Duration::days(1)).max(first.to_string()));
    let hi = end.map_or(last.to_string(), |e| fmt(e + chrono::Duration::days(1)).min(last.to_string()));
    (lo, hi)
}

/// Resources with their objects (`None`: not asked for).
type Items = Vec<(store::Resource, Option<String>)>;

/// The first sync-collection of a calendar with calendar data: everything,
/// or, past [`MAX_RESPONSE_BYTES`], the resources in the order of their last
/// change up to a change to go on from (a token there gives the rest as
/// changes after it). Resources whose changes were pruned from the log
/// share the oldest token and come whole, or the answer is refused (507;
/// the client lists ETags and fetches with multiget instead). Returns the
/// resources and the token's change.
fn first_sync(c: &Connection, coll: &Coll, all: Vec<store::Resource>, top: i64) -> Result<(Items, i64), Fail> {
    let logged: HashMap<String, i64> = store::changes_since(c, coll.cal_id, coll.pruned).map_err(Fail::internal)?.into_iter().collect();
    let mut keyed: Vec<(i64, store::Resource)> = all.into_iter().map(|r| (logged.get(&r.name).copied().unwrap_or(coll.pruned), r)).collect();
    keyed.sort_by_key(|(k, _)| *k);
    let mut budget = Budget::default();
    let mut items = Vec::with_capacity(keyed.len());
    // Where the last run of resources with the same change starts: a cut can only go there.
    let mut boundary = 0;
    for (i, (key, r)) in keyed.iter().enumerate() {
        if i > 0 && *key != keyed[i - 1].0 {
            boundary = i;
        }
        let body = render(c, coll, &r.master_id)?;
        if !budget.spend(body.as_deref()) {
            if boundary == 0 {
                return Err(too_much());
            }
            items.truncate(boundary);
            return Ok((items, keyed[boundary - 1].0));
        }
        items.push((r.clone(), body));
    }
    Ok((items, top))
}

/// A resource as a client gets it.
fn render(c: &Connection, coll: &Coll, master_id: &str) -> Result<Option<String>, Fail> {
    let Some(l) = store::load(c, coll.cal_id, master_id).map_err(Fail::internal)? else { return Ok(None) };
    Ok(l.render(&coll.organizers))
}

/// `If-Match` / `If-None-Match: *` against the resource's current ETag (`None`: not there).
fn check_preconditions(current: Option<&str>, if_match: Option<&[String]>, if_none_match_any: bool) -> Result<(), Fail> {
    let failed = Fail::new(StatusCode::PRECONDITION_FAILED);
    if if_none_match_any && current.is_some() {
        return Err(failed);
    }
    if let Some(tags) = if_match {
        match current {
            None => return Err(failed),
            Some(cur) if !tags.iter().any(|t| t == "*" || t == cur) => return Err(failed),
            _ => {}
        }
    }
    Ok(())
}

fn organizer_fail(e: ShareError) -> Fail {
    match e {
        ShareError::NotOrganizer => Fail::cond(StatusCode::FORBIDDEN, true, "allowed-attendee-scheduling-object-change", None),
        e => share_fail(e),
    }
}

/// The scheduling part of an occurrence: start, end, all-day and the sorted
/// guests (what only the organizer changes).
type TimingKey = (String, String, bool, Vec<String>);

/// [`TimingKey`] of an occurrence's fields.
fn timing_key(f: &Fields) -> TimingKey {
    let mut g = f.attendees.clone();
    g.sort();
    (f.start.clone(), f.end.clone(), f.all_day, g)
}

/// The organizer rule for a PUT over an existing event: someone who does not
/// organize an event with guests may change its title, place and notes, not
/// its times, guests, repetition or changed occurrences.
fn organizer_check(current: &store::Loaded, new: &Projected, actor: &str, who: &sharing::Organizers) -> Result<(), Fail> {
    let m = &new.master;
    let change = UpdateEvent {
        start_time: Some(m.start.clone()),
        end_time: Some(m.end.clone()),
        all_day: Some(m.all_day),
        attendees: Some(serde_json::to_string(&m.attendees).unwrap_or_else(|_| "[]".into())),
        recurrence_rule: Some(m.rule.clone().unwrap_or_default()),
        ..Default::default()
    };
    sharing::check_organizer(&current.master, Some(&change), actor, who).map_err(organizer_fail)?;
    let Some(organizer) = sharing::organizer_of(&current.master, who) else { return Ok(()) };
    if organizer.eq_ignore_ascii_case(actor) {
        return Ok(());
    }
    let old_master = ical_map::fields_of_row(&current.master, true);
    let mut old: Vec<(String, TimingKey)> =
        current.overrides.iter().filter_map(|o| Some((o.recurrence_id.clone()?, timing_key(&ical_map::fields_of_row(o, false))))).collect();
    let mut now: Vec<(String, TimingKey)> = new.overrides.iter().map(|(rid, f)| (rid.clone(), timing_key(f))).collect();
    old.sort();
    now.sort();
    let mut ex_old = old_master.exdates.clone();
    let mut ex_new = m.exdates.clone();
    ex_old.sort();
    ex_new.sort();
    if old != now || ex_old != ex_new {
        return Err(organizer_fail(ShareError::NotOrganizer));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_name_targets_of_the_login() {
        let l = "alice@example.com";
        assert_eq!(target("/dav/principals/alice@example.com/", l), Some(Target::Principal));
        assert_eq!(target("/dav/principals/ALICE%40example.com", l), Some(Target::Principal));
        assert_eq!(target("/dav/calendars/alice@example.com/", l), Some(Target::Home));
        assert_eq!(target("/dav/calendars/alice@example.com/abc/", l), Some(Target::Coll("abc".into())));
        assert_eq!(target("/dav/calendars/alice@example.com/abc/x%20y.ics", l), Some(Target::Resource("abc".into(), "x y.ics".into())));
        assert_eq!(target("/dav/calendars/bob@example.com/", l), None);
        assert_eq!(target("/dav/calendars/", l), None);
        assert_eq!(target("/dav/calendars/alice@example.com/a/b/c", l), None);
        assert!(is_caldav_path("/dav/calendars/x") && is_caldav_path("/dav/principals") && !is_caldav_path("/dav/calendarsx") && !is_caldav_path("/dav/files/"));
    }

    #[test]
    fn collection_names_and_colours() {
        assert!(new_coll_name_ok("4F1C2D7E-AAAA-BBBB-CCCC-123456789ABC"));
        assert!(!new_coll_name_ok("s-abc") && !new_coll_name_ok("S-abc") && !new_coll_name_ok("a/b") && !new_coll_name_ok("inbox") && !new_coll_name_ok(""));
        assert_eq!(hex_color("red"), "#EF4444FF");
        assert_eq!(palette_color("#EF4444FF"), Some("red"));
        assert_eq!(palette_color("#ef4444"), Some("red"));
        assert_eq!(palette_color("red"), None);
        assert_eq!(enc("alice@example.com"), "alice@example.com");
    }

    #[test]
    fn preconditions() {
        assert!(check_preconditions(None, None, true).is_ok());
        assert!(check_preconditions(Some("a"), None, true).is_err());
        assert!(check_preconditions(Some("a"), Some(&["a".into()]), false).is_ok());
        assert!(check_preconditions(Some("a"), Some(&["b".into()]), false).is_err());
        assert!(check_preconditions(None, Some(&["*".into()]), false).is_err());
        assert!(check_preconditions(Some("a"), Some(&["*".into()]), false).is_ok());
    }
}
