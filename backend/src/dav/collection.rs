//! What CalDAV and CardDAV do alike with a collection's members (RFC 4918,
//! 6578, 7232): what changed (`sync-collection`, or a `getetag` listing),
//! bodies by a multiget REPORT in batches, and conditional writes (`PUT`
//! with `If-Match` / `If-None-Match: *`, `DELETE` with `If-Match`), never
//! redirected. Hrefs on another origin than the collection's are ignored,
//! and compared percent-decoded ([`super::path_key`]).

use std::collections::HashSet;

use crate::dav::{self as dav, bodies, DavSession, Req, NS_DAV};
use crate::calendar::http::{codes, status_fail_of, Answer, FetchFail};

/// Largest object kept (inline attachments and photos make the big ones).
pub const MAX_OBJECT_BYTES: usize = 1024 * 1024;
/// Hrefs per multiget at first.
pub const MULTIGET_BATCH: usize = 50;
/// sync-collection rounds for one sync (a server that truncates its answers).
const MAX_SYNC_ROUNDS: usize = 50;

/// What one sync may fetch in bodies, for a source whose stored objects are
/// capped at `stored_max` bytes: that and a tenth more (a changed object
/// replaces an older copy; a mixed collection holds members that are not
/// kept). Past it the sync stops reading, before the store would refuse it.
pub const fn fetch_budget(stored_max: i64) -> usize {
    let max = stored_max as usize;
    max + max / 10
}

fn first_207(answer: &Answer) -> Result<dav::Multistatus, FetchFail> {
    if answer.status != 207 {
        return Err(status_fail_of(answer.status, &answer.headers));
    }
    dav::parse_multistatus(&answer.body)
}

/// A member of a collection as a listing names it.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// Compared form of the path ([`dav::path_key`]).
    pub key: String,
    pub url: url::Url,
    pub etag: Option<String>,
}

/// The members of a collection under `cal` from a multistatus: same origin
/// only, the collection itself and sub-collections left out. Returns
/// (present, deleted keys).
pub(crate) fn members(cal: &url::Url, ms: &dav::Multistatus) -> (Vec<Member>, Vec<String>) {
    let origin = dav::origin_of(cal);
    let own = dav::path_key(cal.path());
    let mut present = Vec::new();
    let mut deleted = Vec::new();
    for item in &ms.items {
        let Some(url) = dav::resolve(cal, &item.href) else { continue };
        let key = dav::path_key(url.path());
        let under = own == "/" || key.starts_with(&format!("{own}/"));
        if dav::origin_of(&url) != origin || key == own || !under {
            continue;
        }
        if item.status == Some(404) {
            deleted.push(key);
            continue;
        }
        if item.prop(NS_DAV, "resourcetype").is_some_and(|r| r.has(NS_DAV, "collection")) {
            continue;
        }
        present.push(Member { key, url, etag: item.text(NS_DAV, "getetag").map(str::to_string) });
    }
    (present, deleted)
}

/// What changed since a sync token.
#[derive(Debug, Default)]
pub struct Changes {
    pub changed: Vec<Member>,
    pub deleted: Vec<String>,
    pub token: Option<String>,
    /// From the start (no token, or the token was refused): members not
    /// listed are gone.
    pub full: bool,
}

/// `REPORT sync-collection` from `token` (none: everything).
pub async fn sync_collection(session: &DavSession<'_>, cal: &url::Url, token: Option<&str>) -> Result<Changes, FetchFail> {
    let mut out = Changes { full: token.is_none(), ..Changes::default() };
    let mut token = token.map(str::to_string);
    let mut restarted = false;
    for _ in 0..MAX_SYNC_ROUNDS {
        let body = bodies::sync_collection(token.as_deref());
        let req = Req { method: "REPORT", url: cal.clone(), depth: Some("0"), body: Some(&body), max: dav::MAX_LISTING_BYTES };
        let answer = session.send(&req).await?;
        // A token the server no longer knows (403/409 valid-sync-token, or
        // another 4xx on some servers): from the start, once.
        if token.is_some() && (400..500).contains(&answer.status) && answer.status != 401 && answer.status != 429 && !restarted {
            restarted = true;
            token = None;
            out = Changes { full: true, ..Changes::default() };
            continue;
        }
        let ms = first_207(&answer)?;
        let own = dav::path_key(cal.path());
        let truncated = ms
            .items
            .iter()
            .any(|i| i.status == Some(507) && dav::resolve(cal, &i.href).is_some_and(|u| dav::path_key(u.path()) == own));
        let (present, deleted) = members(cal, &ms);
        out.changed.extend(present);
        out.deleted.extend(deleted);
        out.token = ms.sync_token.clone().or(token.clone());
        if !truncated || ms.sync_token.is_none() || ms.sync_token == token {
            return Ok(out);
        }
        token = ms.sync_token;
    }
    Ok(out)
}

/// Every member and its etag (`PROPFIND Depth: 1`), for servers without
/// sync-collection.
pub async fn list_etags(session: &DavSession<'_>, cal: &url::Url) -> Result<Vec<Member>, FetchFail> {
    let req = Req { method: "PROPFIND", url: cal.clone(), depth: Some("1"), body: Some(bodies::ETAGS), max: dav::MAX_LISTING_BYTES };
    let answer = session.send(&req).await?;
    Ok(members(cal, &first_207(&answer)?).0)
}

/// One object as fetched.
#[derive(Debug, Clone, PartialEq)]
pub enum Fetched {
    Object { etag: Option<String>, data: String },
    /// Not there any more.
    Gone,
    /// Over [`MAX_OBJECT_BYTES`], or not readable: left out.
    Skipped,
}

/// A multiget REPORT (`body` from the hrefs) whose answers carry each
/// member's data in the property `data` (CalDAV's `calendar-data`, CardDAV's
/// `address-data`), in batches halved when an answer is too large. The
/// bodies kept add up to at most `budget` bytes: past it, `TOO_LARGE`
/// (detail `account`) before another batch is read.
pub(crate) async fn multiget_data(
    session: &DavSession<'_>,
    cal: &url::Url,
    wanted: &[Member],
    body_of: fn(&[String]) -> String,
    data: (&str, &str),
    budget: usize,
) -> Result<Vec<(String, Fetched)>, FetchFail> {
    let mut out = Vec::new();
    let mut total: usize = 0;
    let mut rest: &[Member] = wanted;
    let mut batch = MULTIGET_BATCH;
    while !rest.is_empty() {
        let take = batch.min(rest.len());
        let chunk = &rest[..take];
        let hrefs: Vec<String> = chunk.iter().map(|m| m.url.path().to_string()).collect();
        let body = body_of(&hrefs);
        let req = Req { method: "REPORT", url: cal.clone(), depth: None, body: Some(&body), max: dav::MAX_LISTING_BYTES };
        let ms = match session.send(&req).await {
            Ok(answer) => first_207(&answer)?,
            Err(f) if f.code == codes::TOO_LARGE && take > 1 => {
                batch = (take / 2).max(1);
                continue;
            }
            Err(f) if f.code == codes::TOO_LARGE => {
                out.push((chunk[0].key.clone(), Fetched::Skipped));
                rest = &rest[1..];
                continue;
            }
            Err(f) => return Err(f),
        };
        let mut answered = HashSet::new();
        for item in &ms.items {
            let Some(url) = dav::resolve(cal, &item.href) else { continue };
            let key = dav::path_key(url.path());
            if dav::origin_of(&url) != dav::origin_of(cal) || !chunk.iter().any(|m| m.key == key) || !answered.insert(key.clone()) {
                continue;
            }
            let fetched = match (item.status, item.text(data.0, data.1)) {
                (Some(404), _) => Fetched::Gone,
                (_, Some(data)) if data.len() > MAX_OBJECT_BYTES => Fetched::Skipped,
                (_, Some(data)) => {
                    total = total.saturating_add(data.len());
                    if total > budget {
                        return Err(FetchFail::new(codes::TOO_LARGE).detail("account"));
                    }
                    Fetched::Object { etag: item.text(NS_DAV, "getetag").map(str::to_string), data: data.to_string() }
                }
                (_, None) => Fetched::Gone,
            };
            out.push((key, fetched));
        }
        // Not in the answer at all: gone.
        for m in chunk.iter().filter(|m| !answered.contains(&m.key)) {
            out.push((m.key.clone(), Fetched::Gone));
        }
        rest = &rest[take..];
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Writing (RFC 4791 5.3.2, RFC 7232): conditional PUT and DELETE, never
// redirected
// ---------------------------------------------------------------------------


/// Largest answer to a write or a single GET kept.
pub const MAX_WRITE_ANSWER_BYTES: usize = 64 * 1024;

/// What a write is conditional on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Precondition<'a> {
    /// A new object: `If-None-Match: *` (nothing may exist at the href).
    Create,
    /// The copy Rave has: `If-Match: <etag>`.
    Match(&'a str),
}

/// How a write went.
#[derive(Debug, Clone, PartialEq)]
pub enum Written {
    /// Stored. With an etag the server holds exactly what was sent
    /// (RFC 4791 5.3.4); without one it may have changed it: fetch it.
    Done { etag: Option<String> },
    /// 412: changed on the server since (or, for a create, already there).
    Conflict,
    /// 404/410: the object is not there any more.
    Gone,
}

fn written(answer: &Answer) -> Result<Written, FetchFail> {
    match answer.status {
        200..=299 => {
            let etag = answer
                .headers
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|e| !e.is_empty() && e.len() <= 256 && !e.starts_with("W/"))
                .map(str::to_string);
            Ok(Written::Done { etag })
        }
        412 => Ok(Written::Conflict),
        404 | 410 => Ok(Written::Gone),
        // A write is never sent on to another address.
        300..=399 => Err(FetchFail::new(codes::REDIRECTS).detail("write redirected")),
        s => Err(status_fail_of(s, &answer.headers)),
    }
}

/// `PUT` an object of `content_type` (a vCard: `text/vcard`).
pub(crate) async fn put_as(session: &DavSession<'_>, url: &url::Url, body: &str, pre: Precondition<'_>, content_type: &str) -> Result<Written, FetchFail> {
    let mut headers = vec![("content-type", content_type.to_string())];
    match pre {
        Precondition::Create => headers.push(("if-none-match", "*".to_string())),
        Precondition::Match(etag) => headers.push(("if-match", etag.to_string())),
    }
    let req = Req { method: "PUT", url: url.clone(), depth: None, body: Some(body), max: MAX_WRITE_ANSWER_BYTES };
    written(&session.send_with(&req, &headers).await?)
}

/// `DELETE` an object, if it is still the copy with `etag`.
pub async fn delete(session: &DavSession<'_>, url: &url::Url, etag: &str) -> Result<Written, FetchFail> {
    let req = Req { method: "DELETE", url: url.clone(), depth: None, body: None, max: MAX_WRITE_ANSWER_BYTES };
    written(&session.send_with(&req, &[("if-match", etag.to_string())]).await?)
}


/// `GET` one object, accepted when `valid` says it is what it should be.
pub(crate) async fn get_as(session: &DavSession<'_>, url: &url::Url, accept: &str, valid: fn(&str) -> bool) -> Result<Fetched, FetchFail> {
    let req = Req { method: "GET", url: url.clone(), depth: None, body: None, max: MAX_OBJECT_BYTES };
    let answer = match session.send_with(&req, &[("accept", accept.to_string())]).await {
        Err(f) if f.code == codes::TOO_LARGE => return Ok(Fetched::Skipped),
        other => other?,
    };
    match answer.status {
        200 => {
            let data = String::from_utf8(answer.body).map_err(|_| FetchFail::new(codes::NOT_CALENDAR))?;
            if !valid(&data) {
                return Err(FetchFail::new(codes::NOT_CALENDAR));
            }
            let etag = answer.headers.get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(|e| e.trim().to_string()).filter(|e| !e.is_empty());
            Ok(Fetched::Object { etag, data })
        }
        404 | 410 => Ok(Fetched::Gone),
        s => Err(status_fail_of(s, &answer.headers)),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_stay_under_the_calendar_and_its_origin() {
        let cal = url::Url::parse("https://dav.example.com/cal/user/work/").unwrap();
        let ms = dav::parse_multistatus(
            br#"<d:multistatus xmlns:d="DAV:">
<d:response><d:href>/cal/user/work/</d:href><d:propstat><d:prop><d:getetag>"c"</d:getetag></d:prop></d:propstat></d:response>
<d:response><d:href>/cal/user/work/a%40b.ics</d:href><d:propstat><d:prop><d:getetag>"1"</d:getetag></d:prop></d:propstat></d:response>
<d:response><d:href>https://elsewhere.example.net/cal/user/work/x.ics</d:href><d:propstat><d:prop><d:getetag>"2"</d:getetag></d:prop></d:propstat></d:response>
<d:response><d:href>/cal/user/other/y.ics</d:href><d:propstat><d:prop><d:getetag>"3"</d:getetag></d:prop></d:propstat></d:response>
<d:response><d:href>/cal/user/work/gone.ics</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>
</d:multistatus>"#,
        )
        .unwrap();
        let (present, deleted) = members(&cal, &ms);
        assert_eq!(present.iter().map(|m| (m.key.as_str(), m.etag.as_deref())).collect::<Vec<_>>(), [("/cal/user/work/a@b.ics", Some("\"1\""))]);
        assert_eq!(deleted, ["/cal/user/work/gone.ics"]);
    }
}
