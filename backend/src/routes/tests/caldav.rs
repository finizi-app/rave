//! Rave as a CalDAV server (`crate::caldav_server`) through the router, as a
//! scripted DAV client: discovery from `/.well-known/caldav`, PROPFIND of the
//! principal, home and calendars, GET/PUT/DELETE with ETags and
//! preconditions, the REPORTs (calendar-query, calendar-multiget,
//! sync-collection), MKCALENDAR and PROPPATCH; calendar app passwords (the
//! Files scope does not reach calendars, a combined one reaches both; the
//! rate limit); calendars shared with the user (read-only, write, the
//! organizer rule, revocation at the next request); round trips of what Rave
//! does not model; the switch and the demo.

use super::*;
use base64::Engine;
use serde_json::{Value, json};

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const CAROL: &str = "carol@example.com";

type Auth = (String, String, String);

struct Env {
    _t: TestEnv,
    app: Router,
    services: AppServices,
    alice: (Auth, String),
    bob: (Auth, String),
    carol: (Auth, String),
}

async fn mint_for(services: &AppServices, hash: &str, login: &str, scope: &str) -> String {
    let m = crate::auth::app_tokens::mint();
    let (id, secret, user_hash, scope, login) = (m.id.clone(), m.secret_sha256.clone(), hash.to_string(), scope.to_string(), login.to_string());
    let created = crate::db::server::with_server_db(&services.server_db, move |conn| {
        let row = crate::db::app_tokens::NewToken {
            id: &id,
            user_hash: &user_hash,
            login: &login,
            name: "Phone",
            scope: &scope,
            secret_sha256: &secret,
            created_at: chrono::Utc::now().timestamp(),
        };
        crate::db::app_tokens::create(conn, &row, 25)
    })
    .await
    .unwrap();
    assert!(created);
    m.token
}

fn basic(user: &str, pass: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")))
}

async fn env_with(change: impl FnOnce(&mut AppConfig)) -> Env {
    // Not "development": its permissive CORS layer answers every OPTIONS itself.
    let t = TestEnv::builder(ALICE).config(|c| c.environment = "production".into()).config(change).build();
    let alice = (t.auth.clone(), t.hash.clone());
    let bob = t.add_user(BOB);
    let carol = t.add_user(CAROL);
    let services = t.services.clone();
    let logins = [(ALICE, alice.1.clone()), (BOB, bob.1.clone()), (CAROL, carol.1.clone())];
    crate::db::server::with_server_db(&services.server_db, move |c| {
        for (login, hash) in &logins {
            crate::db::server::record_login(c, login, hash, 1)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let app = create_router(services.clone());
    Env { _t: t, app, services, alice, bob, carol }
}

async fn env() -> Env {
    env_with(|_| {}).await
}

type Answer = (StatusCode, axum::http::HeaderMap, String);

impl Env {
    async fn token(&self, who: &(Auth, String), login: &str, scope: &str) -> String {
        basic(login, &mint_for(&self.services, &who.1, login, scope).await)
    }

    async fn dav(&self, auth: Option<&str>, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> Answer {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(a) = auth {
            req = req.header("authorization", a);
        }
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let res = self.app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn call(&self, who: &(Auth, String), method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-requested-with", "XMLHttpRequest")
            .header("content-type", "application/json");
        for (name, value) in auth_headers(&who.0.0, &who.0.1, &who.0.2) {
            req = req.header(name, value);
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let res = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn uid_of(&self, who: &(Auth, String), id: i64) -> String {
        let hash = who.1.clone();
        crate::db::pool::with_user_db(&self.services.db_pool_manager, &hash, move |c| {
            c.query_row("SELECT uid FROM calendars WHERE id = ?1", [id], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())
        })
        .await
        .unwrap()
    }

    async fn new_calendar(&self, who: &(Auth, String), name: &str) -> (i64, String) {
        let (status, v) = self.call(who, "POST", "/api/calendar/calendars", Some(json!({ "name": name, "color": "green" }))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        let id = v["id"].as_i64().unwrap();
        (id, self.uid_of(who, id).await)
    }

    async fn share(&self, cal: i64, login: &str, role: &str) -> String {
        let (status, v) = self.call(&self.alice, "POST", &format!("/api/calendar/calendars/{cal}/members"), Some(json!({ "login": login, "role": role }))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v["share"].as_str().unwrap().to_string()
    }
}

fn event(uid: &str, start: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T100000Z\r\nDTSTART:{start}\r\nDURATION:PT1H\r\nSUMMARY:{summary}\r\nX-EXAMPLE-KEEP:yes\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn with_guest(uid: &str, start: &str, summary: &str) -> String {
    event(uid, start, summary).replace("X-EXAMPLE-KEEP:yes\r\n", "ORGANIZER:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:guest@example.org\r\n")
}

fn etag(h: &axum::http::HeaderMap) -> Option<String> {
    h.get("etag").map(|v| v.to_str().unwrap().to_string())
}

/// The `<D:href>`s of a multistatus with a 200 propstat, and those answered 404.
fn hrefs(body: &str) -> (Vec<String>, Vec<String>) {
    let doc = roxmltree::Document::parse(body).unwrap_or_else(|e| panic!("{e}: {body}"));
    let (mut ok, mut gone) = (Vec::new(), Vec::new());
    for r in doc.descendants().filter(|n| n.tag_name().name() == "response") {
        let href = r.children().find(|c| c.tag_name().name() == "href").and_then(|h| h.text()).unwrap_or_default().to_string();
        let status = r.children().find(|c| c.tag_name().name() == "status").and_then(|s| s.text()).unwrap_or_default();
        if status.contains("404") { gone.push(href) } else { ok.push(href) }
    }
    (ok, gone)
}

fn sync_token(body: &str) -> String {
    let doc = roxmltree::Document::parse(body).unwrap();
    doc.descendants().rfind(|n| n.tag_name().name() == "sync-token").and_then(|n| n.text()).unwrap().to_string()
}

const PROPS: &str = r#"<?xml version="1.0"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:CS="http://calendarserver.org/ns/" xmlns:A="http://apple.com/ns/ical/"><D:prop><D:resourcetype/><D:displayname/><D:current-user-principal/><D:current-user-privilege-set/><C:calendar-home-set/><CS:getctag/><D:sync-token/><A:calendar-color/><C:supported-calendar-component-set/><D:getetag/></D:prop></D:propfind>"#;

#[tokio::test]
async fn clients_find_the_calendars_from_the_well_known_address() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let (status, h, _) = e.dav(None, "PROPFIND", "/.well-known/caldav", &[], "").await;
    assert_eq!((status, h["location"].to_str().unwrap()), (StatusCode::MOVED_PERMANENTLY, "/dav/"));
    let (status, h, _) = e.dav(None, "OPTIONS", "/dav/", &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let dav = h["dav"].to_str().unwrap();
    assert!(dav.contains("calendar-access") && dav.contains("calendar-auto-schedule"), "{dav}");
    assert!(!h["allow"].to_str().unwrap().contains("LOCK"));
    // Without credentials: the challenge.
    assert_eq!(e.dav(None, "PROPFIND", "/dav/", &[("depth", "0")], PROPS).await.0, StatusCode::UNAUTHORIZED);

    let (status, _, body) = e.dav(Some(&a), "PROPFIND", "/dav/", &[("depth", "0")], PROPS).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(body.contains("<D:current-user-principal><D:href>/dav/principals/alice@example.com/</D:href>"), "{body}");
    let (status, _, body) = e.dav(Some(&a), "PROPFIND", "/dav/principals/alice@example.com/", &[("depth", "0")], PROPS).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(body.contains("<C:calendar-home-set><D:href>/dav/calendars/alice@example.com/</D:href>"), "{body}");
    assert!(body.contains("<D:principal/>"));

    let uid = e.uid_of(&e.alice, 1).await;
    let (status, _, body) = e.dav(Some(&a), "PROPFIND", "/dav/calendars/alice@example.com/", &[("depth", "1")], PROPS).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    let (ok, _) = hrefs(&body);
    assert!(ok.contains(&format!("/dav/calendars/alice@example.com/{uid}/")), "{body}");
    assert!(body.contains("<C:calendar/>") && body.contains("<CS:getctag>") && body.contains("<D:sync-token>https://rave/sync/"), "{body}");
    assert!(body.contains("<D:displayname>Rave</D:displayname>") && body.contains("<D:write-content/>") && body.contains("<C:comp name=\"VEVENT\"/>"), "{body}");
    assert!(body.contains("<A:calendar-color>#3B82F6FF</A:calendar-color>"), "{body}");
    // Depth infinity is refused, another user's home is not there.
    let (status, _, body) = e.dav(Some(&a), "PROPFIND", "/dav/calendars/alice@example.com/", &[("depth", "infinity")], PROPS).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("propfind-finite-depth"));
    assert_eq!(e.dav(Some(&a), "PROPFIND", "/dav/calendars/bob@example.com/", &[("depth", "0")], PROPS).await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(Some(&a), "PROPFIND", "/dav/principals/bob@example.com/", &[("depth", "0")], PROPS).await.0, StatusCode::NOT_FOUND);
    // The collection itself, Depth 0 and an allprop.
    let (status, _, body) = e.dav(Some(&a), "PROPFIND", &format!("/dav/calendars/alice@example.com/{uid}/"), &[("depth", "0")], "").await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(body.contains("<D:supported-report-set>") && body.contains("<C:calendar-multiget/>"), "{body}");
}

#[tokio::test]
async fn events_are_put_fetched_changed_and_deleted_with_etags() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/phone-1.ics");
    let body = event("phone-1@example.com", "20270301T090000Z", "Dentist");

    let (status, h, _) = e.dav(Some(&a), "PUT", &res, &[("if-none-match", "*"), ("content-type", "text/calendar")], &body).await;
    assert_eq!(status, StatusCode::CREATED);
    let tag = etag(&h).expect("stored as sent: a strong ETag");
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[("if-none-match", "*")], &body).await.0, StatusCode::PRECONDITION_FAILED);
    let (status, h, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert_eq!((status, got.as_str()), (StatusCode::OK, body.as_str()), "byte for byte");
    assert_eq!(etag(&h).as_deref(), Some(tag.as_str()));
    assert!(h["content-type"].to_str().unwrap().starts_with("text/calendar"));

    // The web app shows it, in the default calendar, made by the phone's user.
    let (status, v) = e.call(&e.alice, "GET", "/api/calendar/events?start=2027-03-01T00:00:00&end=2027-03-02T00:00:00", None).await;
    assert_eq!(status, StatusCode::OK);
    let ev = v["events"].as_array().unwrap().iter().find(|x| x["title"] == "Dentist").cloned().expect("listed");
    assert_eq!((ev["start_time"].as_str(), ev["end_time"].as_str(), ev["calendar_id"].as_i64()), (Some("2027-03-01T09:00:00Z"), Some("2027-03-01T10:00:00Z"), Some(1)));

    // Changed: If-Match must be the current ETag.
    let changed = body.replace("Dentist", "Dentist (moved)");
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[("if-match", "\"nope\"")], &changed).await.0, StatusCode::PRECONDITION_FAILED);
    let (status, h, _) = e.dav(Some(&a), "PUT", &res, &[("if-match", &tag)], &changed).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let tag2 = etag(&h).unwrap();
    assert_ne!(tag, tag2);

    // Changed in Rave: the phone gets the change, and what Rave does not model stays.
    let id = ev["id"].as_str().unwrap();
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "title": "Tandläkare" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, h, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert!(got.contains("SUMMARY:Tandläkare") && got.contains("X-EXAMPLE-KEEP:yes") && got.contains("DURATION:PT1H"), "{got}");
    assert_ne!(etag(&h).unwrap(), tag2);
    let tag3 = etag(&h).unwrap();

    // Not one event, a task, another resource with the same UID.
    let (status, _, b) = e.dav(Some(&a), "PUT", &format!("/dav/calendars/alice@example.com/{uid}/t.ics"), &[], "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:t\r\nSUMMARY:x\r\nEND:VTODO\r\nEND:VCALENDAR\r\n").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(b.contains("supported-calendar-component"), "{b}");
    let (status, _, b) = e.dav(Some(&a), "PUT", &format!("/dav/calendars/alice@example.com/{uid}/x.ics"), &[], "not a calendar").await;
    assert!(status == StatusCode::FORBIDDEN && b.contains("valid-calendar-data"), "{status} {b}");
    let (status, _, b) = e.dav(Some(&a), "PUT", &format!("/dav/calendars/alice@example.com/{uid}/other.ics"), &[], &body).await;
    assert!(status == StatusCode::FORBIDDEN && b.contains("no-uid-conflict") && b.contains("phone-1.ics"), "{status} {b}");
    assert_eq!(e.dav(Some(&a), "PUT", "/dav/calendars/alice@example.com/nope/x.ics", &[], &body).await.0, StatusCode::NOT_FOUND);

    // Deleted with the right ETag only.
    assert_eq!(e.dav(Some(&a), "DELETE", &res, &[("if-match", &tag2)], "").await.0, StatusCode::PRECONDITION_FAILED);
    assert_eq!(e.dav(Some(&a), "DELETE", &res, &[("if-match", &tag3)], "").await.0, StatusCode::NO_CONTENT);
    assert_eq!(e.dav(Some(&a), "GET", &res, &[], "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(Some(&a), "DELETE", &res, &[], "").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn reports_query_multiget_and_sync() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let coll = format!("/dav/calendars/alice@example.com/{uid}/");
    for (name, start) in [("dec", "20261215T090000Z"), ("jun", "20270615T090000Z")] {
        assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}{name}.ics"), &[], &event(&format!("{name}@x"), start, name)).await.0, StatusCode::CREATED);
    }
    // A weekly series from 2026 reaches into March 2027.
    let weekly = event("weekly@x", "20260105T080000Z", "weekly").replace("DURATION:PT1H\r\n", "DURATION:PT1H\r\nRRULE:FREQ=WEEKLY\r\n");
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}weekly.ics"), &[], &weekly).await.0, StatusCode::CREATED);

    let query = |start: &str, end: &str| {
        format!(
            r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:time-range start="{start}" end="{end}"/></C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#
        )
    };
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], &query("20261201T000000Z", "20261231T000000Z")).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    let (ok, _) = hrefs(&body);
    assert!(ok.contains(&format!("{coll}dec.ics")) && ok.contains(&format!("{coll}weekly.ics")) && !ok.contains(&format!("{coll}jun.ics")), "{ok:?}");
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], &query("20270601T000000Z", "20270701T000000Z")).await;
    let (ok, _) = hrefs(&body);
    assert!(ok.contains(&format!("{coll}jun.ics")) && !ok.contains(&format!("{coll}dec.ics")), "{ok:?}");
    // Tasks: none here.
    let todo = r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VTODO"/></C:comp-filter></C:filter></C:calendar-query>"#;
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], todo).await;
    assert!(hrefs(&body).0.is_empty(), "{body}");
    let unsupported = r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:prop-filter name="SUMMARY"><C:text-match>x</C:text-match></C:prop-filter></C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#;
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], unsupported).await;
    assert!(status == StatusCode::FORBIDDEN && body.contains("supported-filter"), "{status} {body}");

    // Multiget: with calendar data, an absolute URL too; an unknown href is 404.
    let multiget = format!(
        r#"<C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data/></D:prop><D:href>{coll}dec.ics</D:href><D:href>https://mail.example.com{coll}jun.ics</D:href><D:href>{coll}missing.ics</D:href><D:href>/dav/calendars/bob@example.com/x/y.ics</D:href></C:calendar-multiget>"#
    );
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], &multiget).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    let (ok, gone) = hrefs(&body);
    assert_eq!(ok.len(), 2, "{body}");
    assert_eq!(gone.len(), 2, "{body}");
    assert!(body.contains("SUMMARY:dec") && body.contains("SUMMARY:jun"), "{body}");

    // Sync: everything first, then only what changed, removals as 404.
    let sync = |token: &str| format!(r#"<D:sync-collection xmlns:D="DAV:"><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#);
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync("")).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert_eq!(hrefs(&body).0.len(), 3, "{body}");
    let t1 = sync_token(&body);
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(&t1)).await;
    assert_eq!(hrefs(&body), (vec![], vec![]), "nothing changed: {body}");
    assert_eq!(sync_token(&body), t1);
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}new.ics"), &[], &event("new@x", "20270101T090000Z", "new")).await.0, StatusCode::CREATED);
    assert_eq!(e.dav(Some(&a), "DELETE", &format!("{coll}dec.ics"), &[], "").await.0, StatusCode::NO_CONTENT);
    // A web change counts too.
    let (status, v) = e.call(&e.alice, "POST", "/api/calendar/events", Some(json!({ "title": "Web", "start_time": "2027-02-01T09:00:00", "end_time": "2027-02-01T10:00:00" }))).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(&t1)).await;
    let (ok, gone) = hrefs(&body);
    assert_eq!(gone, vec![format!("{coll}dec.ics")], "{body}");
    assert_eq!(ok.len(), 2, "new.ics and the web event: {body}");
    assert!(ok.contains(&format!("{coll}new.ics")));
    let t2 = sync_token(&body);
    assert_ne!(t1, t2);
    // A limit truncates (507 for the collection) with a token to go on from.
    let limited = sync(&t1).replace("<D:prop>", "<D:limit><D:nresults>1</D:nresults></D:limit><D:prop>");
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &limited).await;
    assert!(body.contains("507") && body.contains("number-of-matches-within-limits"), "{body}");
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(&sync_token(&body))).await;
    assert_eq!(hrefs(&body).0.len() + hrefs(&body).1.len(), 2, "the rest: {body}");
    // Tokens that are not this collection's, or from the future, or pruned away.
    for bad in ["garbage", "https://rave/sync/other/1", &format!("https://rave/sync/{uid}/999999")] {
        let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(bad)).await;
        assert!(status == StatusCode::FORBIDDEN && body.contains("valid-sync-token"), "{bad}: {status} {body}");
    }
    let hash = e.alice.1.clone();
    crate::db::pool::with_user_db(&e.services.db_pool_manager, &hash, |c| {
        c.execute("UPDATE calendar_changes SET at = 0 WHERE seq <= (SELECT MAX(seq) - 1 FROM calendar_changes)", []).map_err(|x| x.to_string())?;
        crate::db::calendars::prune_changes(c, chrono::Utc::now().timestamp()).map_err(|x| x.to_string())
    })
    .await
    .unwrap();
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(&t1)).await;
    assert!(status == StatusCode::FORBIDDEN && body.contains("valid-sync-token"), "a pruned token: {status} {body}");
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync("")).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    let fresh = sync_token(&body);
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(&fresh)).await;
    assert_eq!((status, hrefs(&body)), (StatusCode::MULTI_STATUS, (vec![], vec![])), "a fresh token after a resync works");
    // Other reports are not supported.
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], r#"<D:expand-property xmlns:D="DAV:"/>"#).await;
    assert!(status == StatusCode::FORBIDDEN && body.contains("supported-report"), "{status}");
}

#[tokio::test]
async fn a_start_only_time_range_finds_every_series_with_an_occurrence_after_it() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let coll = format!("/dav/calendars/alice@example.com/{uid}/");
    let series = |name: &str, start: &str, rule: &str| event(&format!("{name}@x"), start, name).replace("DURATION:PT1H\r\n", &format!("DURATION:PT1H\r\nRRULE:{rule}\r\n"));
    let objects = [
        // Hourly since 2000: the listing's expansion gives up long before 2026.
        ("hourly", series("hourly", "20000101T000000Z", "FREQ=HOURLY")),
        ("weekly", series("weekly", "19900101T090000Z", "FREQ=WEEKLY")),
        ("ended", series("ended", "20200101T090000Z", "FREQ=WEEKLY;COUNT=3")),
        ("far", event("far@x", "21500101T090000Z", "far")),
        ("past", event("past@x", "20200101T090000Z", "past")),
    ];
    for (name, obj) in &objects {
        assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}{name}.ics"), &[], obj).await.0, StatusCode::CREATED, "{name}");
    }
    // DAVx⁵ with a past-event limit asks a range with a start only.
    let query = r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:time-range start="20261201T000000Z"/></C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#;
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], query).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    let mut found: Vec<String> = hrefs(&body).0.iter().filter_map(|h| h.strip_prefix(&coll).map(str::to_string)).collect();
    found.sort();
    assert_eq!(found, ["far.ics", "hourly.ics", "weekly.ics"], "{body}");
}

#[tokio::test]
async fn control_characters_never_break_a_reports_xml() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let coll = format!("/dav/calendars/alice@example.com/{uid}/");
    // Text pasted from a word processor: a vertical tab and a C0 control.
    let pasted = event("pasted@x", "20270301T090000Z", "Line\u{b}break").replace("X-EXAMPLE-KEEP:yes", "DESCRIPTION:a\u{1}b");
    let (status, h, _) = e.dav(Some(&a), "PUT", &format!("{coll}pasted.ics"), &[], &pasted).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(etag(&h).is_none(), "stored otherwise than sent: no ETag, the client fetches it");
    let (_, _, got) = e.dav(Some(&a), "GET", &format!("{coll}pasted.ics"), &[], "").await;
    assert!(got.contains("SUMMARY:Line break") && got.contains("DESCRIPTION:a b") && got.chars().all(crate::caldav_server::ical_map::xml_char), "{got:?}");
    // A resource name with one is refused.
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}x%01.ics"), &[], &event("x@x", "20270301T090000Z", "x")).await.0, StatusCode::FORBIDDEN);

    // An object stored before (or text from elsewhere) is cleaned on the way out.
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}old.ics"), &[], &event("old@x", "20270302T090000Z", "old")).await.0, StatusCode::CREATED);
    let hash = e.alice.1.clone();
    crate::db::pool::with_user_db(&e.services.db_pool_manager, &hash, |c| {
        c.execute("UPDATE calendar_events SET raw_ical = replace(raw_ical, 'X-EXAMPLE-KEEP:yes', 'X-EXAMPLE-KEEP:y' || char(1) || 'es') WHERE uid = 'old@x'", [])
            .map_err(|x| x.to_string())
    })
    .await
    .unwrap();
    let sync = r#"<D:sync-collection xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:sync-token/><D:sync-level>1</D:sync-level><D:prop><D:getetag/><C:calendar-data/></D:prop></D:sync-collection>"#;
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], sync).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert_eq!(hrefs(&body).0.len(), 2, "parses as XML: {body:?}");
    assert!(body.contains("X-EXAMPLE-KEEP:y es") && body.chars().all(crate::caldav_server::ical_map::xml_char), "{body:?}");
}

/// Makes the object of `uid` about `mb` MB bigger (an X- property), past what a PUT may send.
async fn inflate(e: &Env, uid: &str, mb: usize) {
    let (hash, uid) = (e.alice.1.clone(), uid.to_string());
    crate::db::pool::with_user_db(&e.services.db_pool_manager, &hash, move |c| {
        c.execute(
            "UPDATE calendar_events SET raw_ical = replace(raw_ical, 'X-EXAMPLE-KEEP:yes', 'X-EXAMPLE-KEEP:' || hex(zeroblob(?2))) WHERE uid = ?1",
            rusqlite::params![uid, mb * 1024 * 1024 / 2],
        )
        .map_err(|x| x.to_string())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn objects_calendars_and_answers_have_a_size_limit() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let coll = format!("/dav/calendars/alice@example.com/{uid}/");
    let max = crate::caldav_server::ical_map::MAX_OBJECT_BYTES;
    let sized = |name: &str, bytes: usize| {
        let base = event(&format!("{name}@x"), "20270301T090000Z", name);
        base.replace("X-EXAMPLE-KEEP:yes", &format!("X-EXAMPLE-KEEP:{}", "y".repeat(bytes - base.len() + 3)))
    };
    // One object: up to the limit the collection says.
    let (_, _, body) = e.dav(Some(&a), "PROPFIND", &coll, &[("depth", "0")], r#"<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:max-resource-size/></D:prop></D:propfind>"#).await;
    assert!(body.contains(&format!("<C:max-resource-size>{max}</C:max-resource-size>")), "{body}");
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}big.ics"), &[], &sized("big", max)).await.0, StatusCode::CREATED);
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}huge.ics"), &[], &sized("huge", max + 1)).await.0, StatusCode::PAYLOAD_TOO_LARGE);

    // Answers: two objects of 9 MB (stored before the limit) are more than one answer carries.
    for name in ["one", "two"] {
        assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}{name}.ics"), &[], &event(&format!("{name}@x"), "20270302T090000Z", name)).await.0, StatusCode::CREATED);
    }
    let sync = |token: &str| format!(r#"<D:sync-collection xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:sync-token>{token}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/><C:calendar-data/></D:prop></D:sync-collection>"#);
    let t0 = sync_token(&e.dav(Some(&a), "REPORT", &coll, &[], &sync("")).await.2);
    inflate(&e, "one@x", 9).await;
    inflate(&e, "two@x", 9).await;
    let multiget = format!(r#"<C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-data/></D:prop><D:href>{coll}one.ics</D:href><D:href>{coll}two.ics</D:href></C:calendar-multiget>"#);
    let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &multiget).await;
    assert!(status == StatusCode::INSUFFICIENT_STORAGE && body.contains("number-of-matches-within-limits"), "{status} {}", &body[..body.len().min(300)]);
    let one = multiget.replace(&format!("<D:href>{coll}two.ics</D:href>"), "");
    assert_eq!(e.dav(Some(&a), "REPORT", &coll, &[], &one).await.0, StatusCode::MULTI_STATUS, "one at a time");
    let propfind = r#"<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data/></D:prop></D:propfind>"#;
    assert_eq!(e.dav(Some(&a), "PROPFIND", &coll, &[("depth", "1")], propfind).await.0, StatusCode::INSUFFICIENT_STORAGE);
    let query = r#"<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-data/></D:prop><C:filter><C:comp-filter name="VCALENDAR"/></C:filter></C:calendar-query>"#;
    assert_eq!(e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], query).await.0, StatusCode::INSUFFICIENT_STORAGE);
    // sync-collection is cut with a token to go on from, the first one and after a token.
    for start in ["", t0.as_str()] {
        let (status, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(start)).await;
        assert_eq!(status, StatusCode::MULTI_STATUS);
        assert!(body.contains("507") && body.contains("number-of-matches-within-limits"), "cut ({start})");
        let (ok, _) = hrefs(&body);
        let first: Vec<&String> = ok.iter().filter(|h| h.ends_with("/one.ics") || h.ends_with("/two.ics")).collect();
        assert_eq!(first.len(), 1, "one of the two ({start}): {ok:?}");
        let (status, _, rest) = e.dav(Some(&a), "REPORT", &coll, &[], &sync(&sync_token(&body))).await;
        assert_eq!(status, StatusCode::MULTI_STATUS);
        let (ok, _) = hrefs(&rest);
        let other = if first[0].ends_with("/one.ics") { "/two.ics" } else { "/one.ics" };
        assert!(ok.iter().any(|h| h.ends_with(other)) && !rest.contains("number-of-matches-within-limits"), "the rest ({start}): {ok:?}");
    }

    // A calendar: 50 MB of objects. Past it a new object is refused, a change that does not grow one goes.
    let hash = e.alice.1.clone();
    crate::db::pool::with_user_db(&e.services.db_pool_manager, &hash, |c| {
        c.execute("UPDATE calendar_events SET raw_ical = raw_ical || hex(zeroblob(16 * 1024 * 1024)) WHERE uid = 'big@x'", []).map_err(|x| x.to_string())
    })
    .await
    .unwrap();
    let (status, _, body) = e.dav(Some(&a), "PUT", &format!("{coll}new.ics"), &[], &event("new@x", "20270303T090000Z", "new")).await;
    assert!(status == StatusCode::INSUFFICIENT_STORAGE && body.contains("quota-not-exceeded"), "{status} {body}");
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}one.ics"), &[], &event("one@x", "20270302T090000Z", "one (smaller)")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}new.ics"), &[], &event("new@x", "20270303T090000Z", "new")).await.0, StatusCode::CREATED, "room again");
}

#[tokio::test]
async fn requests_in_progress_per_app_password_are_limited() {
    let e = env().await;
    let token = mint_for(&e.services, &e.alice.1, ALICE, "calendar:dav").await;
    let a = basic(ALICE, &token);
    let id = token.strip_prefix("rave_").and_then(|t| t.split_once('_')).map(|(id, _)| id.to_string()).unwrap();
    let held: Vec<_> = (0..crate::caldav_server::rate::MAX_IN_FLIGHT).map(|_| crate::caldav_server::rate::in_flight().enter(&id).unwrap()).collect();
    let (status, h, _) = e.dav(Some(&a), "PROPFIND", "/dav/calendars/alice@example.com/", &[("depth", "0")], "").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(h.contains_key("retry-after"));
    drop(held);
    assert_eq!(e.dav(Some(&a), "PROPFIND", "/dav/calendars/alice@example.com/", &[("depth", "0")], "").await.0, StatusCode::MULTI_STATUS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_with_the_same_precondition_succeed_once() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/race.ics");
    let count = |statuses: &[StatusCode], s: StatusCode| statuses.iter().filter(|x| **x == s).count();
    for round in 0..3 {
        let body = event(&format!("race{round}@x"), "20270301T090000Z", "race");
        // Made by four clients at once: one makes it.
        let puts = (0..4).map(|i| {
            let (e, a, res, body) = (&e, &a, &res, body.replace("SUMMARY:race", &format!("SUMMARY:race {i}")));
            async move { e.dav(Some(a), "PUT", res, &[("if-none-match", "*")], &body).await.0 }
        });
        let statuses = futures::future::join_all(puts).await;
        assert_eq!((count(&statuses, StatusCode::CREATED), count(&statuses, StatusCode::PRECONDITION_FAILED)), (1, 3), "{statuses:?}");
        // Changed by four clients from the same ETag: one changes it.
        let tag = etag(&e.dav(Some(&a), "GET", &res, &[], "").await.1).unwrap();
        let puts = (0..4).map(|i| {
            let (e, a, res, tag, body) = (&e, &a, &res, &tag, body.replace("SUMMARY:race", &format!("SUMMARY:changed {i}")));
            async move { e.dav(Some(a), "PUT", res, &[("if-match", tag)], &body).await.0 }
        });
        let statuses = futures::future::join_all(puts).await;
        assert_eq!((count(&statuses, StatusCode::NO_CONTENT), count(&statuses, StatusCode::PRECONDITION_FAILED)), (1, 3), "{statuses:?}");
        // Deleted by four clients from the same ETag: one deletes it.
        let tag = etag(&e.dav(Some(&a), "GET", &res, &[], "").await.1).unwrap();
        let dels = (0..4).map(|_| {
            let (e, a, res, tag) = (&e, &a, &res, &tag);
            async move { e.dav(Some(a), "DELETE", res, &[("if-match", tag)], "").await.0 }
        });
        let statuses = futures::future::join_all(dels).await;
        assert_eq!(count(&statuses, StatusCode::NO_CONTENT), 1, "{statuses:?}");
        assert_eq!(count(&statuses, StatusCode::NO_CONTENT) + count(&statuses, StatusCode::NOT_FOUND) + count(&statuses, StatusCode::PRECONDITION_FAILED), 4, "{statuses:?}");
    }
}

#[tokio::test]
async fn organizers_and_occurrence_colours_survive_the_round_trip() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let coll = format!("/dav/calendars/alice@example.com/{uid}/");
    let hash = e.alice.1.clone();
    let sql = |q: &'static str| {
        let (hash, services) = (hash.clone(), e.services.clone());
        async move { crate::db::pool::with_user_db(&services.db_pool_manager, &hash, move |c| c.execute(q, []).map_err(|x| x.to_string())).await.unwrap() }
    };

    // An ORGANIZER without guests is the client's to keep: served as sent.
    let lone = event("lone@x", "20270301T090000Z", "Lone").replace("X-EXAMPLE-KEEP:yes", "ORGANIZER:mailto:alice@example.com");
    let (status, h, _) = e.dav(Some(&a), "PUT", &format!("{coll}lone.ics"), &[], &lone).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(etag(&h).is_some(), "stored as sent");
    assert_eq!(e.dav(Some(&a), "GET", &format!("{coll}lone.ics"), &[], "").await.2, lone);

    // Changed occurrences keep the colour the web gave them while they are there.
    let series = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\n\
BEGIN:VEVENT\r\nUID:col@x\r\nDTSTAMP:20261201T100000Z\r\nDTSTART:20270104T090000Z\r\nDTEND:20270104T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=5\r\nSUMMARY:Weekly\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:col@x\r\nDTSTAMP:20261201T100000Z\r\nRECURRENCE-ID:20270111T090000Z\r\nDTSTART:20270111T110000Z\r\nDTEND:20270111T120000Z\r\nSUMMARY:Weekly (late)\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:col@x\r\nDTSTAMP:20261201T100000Z\r\nRECURRENCE-ID:20270118T090000Z\r\nDTSTART:20270118T110000Z\r\nDTEND:20270118T120000Z\r\nSUMMARY:Weekly (late again)\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}col.ics"), &[], series).await.0, StatusCode::CREATED);
    sql("UPDATE calendar_events SET color = 'red' WHERE series_id IS NOT NULL AND uid = 'col@x'").await;
    let changed = series.replace("SUMMARY:Weekly\r\n", "SUMMARY:Weekly sync\r\n").replace("SUMMARY:Weekly (late again)", "SUMMARY:Weekly (later)");
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}col.ics"), &[], &changed).await.0, StatusCode::NO_CONTENT);
    let colours = || {
        let (hash, services) = (hash.clone(), e.services.clone());
        async move {
            crate::db::pool::with_user_db(&services.db_pool_manager, &hash, |c| {
                let mut st = c.prepare("SELECT recurrence_id, color FROM calendar_events WHERE series_id IS NOT NULL AND uid = 'col@x' ORDER BY recurrence_id").unwrap();
                Ok(st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))).unwrap().map(Result::unwrap).collect::<Vec<_>>())
            })
            .await
            .unwrap()
        }
    };
    assert_eq!(colours().await, [("2027-01-11T09:00:00Z".to_string(), Some("red".to_string())), ("2027-01-18T09:00:00Z".to_string(), Some("red".to_string()))]);
    // One changed occurrence back to the series' times: its row and colour go.
    let from = changed.find("BEGIN:VEVENT\r\nUID:col@x\r\nDTSTAMP:20261201T100000Z\r\nRECURRENCE-ID:20270118").unwrap();
    let to = from + changed[from..].find("END:VEVENT\r\n").unwrap() + "END:VEVENT\r\n".len();
    let fewer = format!("{}{}", &changed[..from], &changed[to..]);
    assert_eq!(e.dav(Some(&a), "PUT", &format!("{coll}col.ics"), &[], &fewer).await.0, StatusCode::NO_CONTENT);
    assert_eq!(colours().await, [("2027-01-11T09:00:00Z".to_string(), Some("red".to_string()))]);

    // A meeting that names no organizer is its maker's, not the calendar owner's.
    let (fam, fam_uid) = e.new_calendar(&e.alice, "Family").await;
    let share = e.share(fam, BOB, "write").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let res = format!("/dav/calendars/bob@example.com/s-{share}/bobs.ics");
    assert_eq!(e.dav(Some(&b), "PUT", &res, &[], &event("bobs@x", "20270305T090000Z", "Bob's")).await.0, StatusCode::CREATED);
    sql("UPDATE calendar_events SET attendees = '[\"guest@example.org\"]', organizer = '', raw_ical = NULL, created_by = 'bob@example.com' WHERE uid = 'bobs@x'").await;
    let (status, _, got) = e.dav(Some(&b), "GET", &res, &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(got.contains("ORGANIZER:mailto:bob@example.com") && !got.contains("ORGANIZER:mailto:alice"), "{got}");
    // Once its maker may no longer change the calendar, it is the owner's.
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{fam}/members/{share}"), Some(json!({ "role": "read" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, _, got) = e.dav(Some(&a), "GET", &format!("/dav/calendars/alice@example.com/{fam_uid}/bobs.ics"), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(got.contains("ORGANIZER:mailto:alice@example.com") && !got.contains("ORGANIZER:mailto:bob"), "{got}");
}

#[tokio::test]
async fn app_passwords_for_calendars_files_or_both() {
    let e = env_with(|c| c.files_enabled = true).await;
    let home = "/dav/calendars/alice@example.com/";
    let cal = e.token(&e.alice, ALICE, "calendar:dav").await;
    let files = e.token(&e.alice, ALICE, "files:webdav").await;
    let both = e.token(&e.alice, ALICE, "files:webdav calendar:dav").await;
    let badge = e.token(&e.alice, ALICE, "unread:read").await;
    assert_eq!(e.dav(Some(&cal), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::MULTI_STATUS);
    assert_eq!(e.dav(Some(&files), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::FORBIDDEN, "a Files app password");
    assert_eq!(e.dav(Some(&cal), "PROPFIND", "/dav/files/", &[("depth", "0")], "").await.0, StatusCode::FORBIDDEN, "a calendar app password");
    assert_eq!(e.dav(Some(&both), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::MULTI_STATUS);
    assert_eq!(e.dav(Some(&both), "PROPFIND", "/dav/files/", &[("depth", "0")], "").await.0, StatusCode::MULTI_STATUS);
    assert_eq!(e.dav(Some(&badge), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(e.dav(Some(&basic(ALICE, "rave_wrong_secret")), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::UNAUTHORIZED);
    // The account password never works; another login with alice's app password neither.
    assert_eq!(e.dav(Some(&basic(ALICE, "password")), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::UNAUTHORIZED);
    let pass = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(cal.trim_start_matches("Basic ")).unwrap()).unwrap();
    let pass = pass.split_once(':').unwrap().1.to_string();
    assert_eq!(e.dav(Some(&basic(BOB, &pass)), "PROPFIND", "/dav/calendars/bob@example.com/", &[("depth", "0")], "").await.0, StatusCode::UNAUTHORIZED);
    // The root lists Files only for an app password that reaches them.
    let (_, _, body) = e.dav(Some(&cal), "PROPFIND", "/dav/", &[("depth", "1")], "").await;
    assert!(!body.contains("/dav/files/") && body.contains("current-user-principal"), "{body}");
    let (_, _, body) = e.dav(Some(&files), "PROPFIND", "/dav/", &[("depth", "1")], "").await;
    assert!(body.contains("/dav/files/") && !body.contains("current-user-principal"), "{body}");

    // Made in Settings after a fresh confirmation; scopes in canonical order.
    let (status, v) = e.call(&e.alice, "POST", "/api/tokens", Some(json!({ "name": "Phone", "scope": "calendar:dav" }))).await;
    assert_eq!((status, v["error"]["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("REAUTH_REQUIRED")), "{v}");
    e.services.admin.stamp_ago(&e.alice.0.1, std::time::Duration::from_secs(1));
    let (status, v) = e.call(&e.alice, "POST", "/api/tokens", Some(json!({ "name": "Phone", "scope": "calendar:dav files:webdav" }))).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    assert_eq!((v["scope"].as_str(), v["login"].as_str()), (Some("files:webdav calendar:dav"), Some(ALICE)));
    let made = basic(ALICE, v["token"].as_str().unwrap());
    assert_eq!(e.dav(Some(&made), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::MULTI_STATUS);
    for bad in ["calendar:dav mail.read", "calendar:write", ""] {
        let (status, v) = e.call(&e.alice, "POST", "/api/tokens", Some(json!({ "name": "Phone", "scope": bad }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    // A password change revokes calendar app passwords too.
    let hash = e.alice.1.clone();
    let revoked = crate::db::server::with_server_db(&e.services.server_db, move |c| crate::db::app_tokens::revoke_user_mcp(c, &hash)).await.unwrap();
    assert_eq!(revoked.len(), 4, "calendar, files, both, made; not the badge");
    assert_eq!(e.dav(Some(&made), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn requests_per_app_password_are_limited() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let other = e.token(&e.alice, ALICE, "calendar:dav").await;
    let home = "/dav/calendars/alice@example.com/";
    let mut limited = None;
    for i in 0..(crate::caldav_server::rate::BURST as usize + 5) {
        let (status, h, _) = e.dav(Some(&a), "GET", &format!("{home}x/{i}.ics"), &[], "").await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            assert!(h.contains_key("retry-after"));
            limited = Some(i);
            break;
        }
    }
    // The bucket refills at one request a second while the loop runs.
    let limited = limited.expect("limited after the burst");
    assert!(limited >= crate::caldav_server::rate::BURST as usize, "{limited}");
    assert_eq!(e.dav(Some(&other), "PROPFIND", home, &[("depth", "0")], "").await.0, StatusCode::MULTI_STATUS, "per app password");
}

#[tokio::test]
async fn calendars_shared_with_the_user_are_read_only_or_writable_by_role() {
    let e = env().await;
    let (fam, fam_uid) = e.new_calendar(&e.alice, "Family").await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let c = e.token(&e.carol, CAROL, "calendar:dav").await;
    let alice_res = |n: &str| format!("/dav/calendars/alice@example.com/{fam_uid}/{n}");
    assert_eq!(e.dav(Some(&a), "PUT", &alice_res("dinner.ics"), &[], &event("dinner@x", "20270301T170000Z", "Dinner")).await.0, StatusCode::CREATED);

    let share = e.share(fam, BOB, "read").await;
    let coll = format!("/dav/calendars/bob@example.com/s-{share}/");
    let (status, _, body) = e.dav(Some(&b), "PROPFIND", "/dav/calendars/bob@example.com/", &[("depth", "1")], PROPS).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(hrefs(&body).0.contains(&coll), "{body}");
    // (The test users' default calendars come from one template database and
    // share a uid; real ones do not.) Alice's default calendar is not shared.
    assert_eq!(hrefs(&body).0.len(), 3, "home, bob's own, the share: {body}");
    assert!(!body.contains(&fam_uid), "the owner's calendar ids are not shown: {body}");
    assert!(body.contains("Family (alice@example.com)"), "{body}");
    // Read-only: privileges say so, writes are refused.
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", &coll, &[("depth", "0")], PROPS).await;
    assert!(body.contains("<D:read/>") && !body.contains("<D:write-content/>"), "{body}");
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", &coll, &[("depth", "1")], PROPS).await;
    assert!(hrefs(&body).0.contains(&format!("{coll}dinner.ics")), "{body}");
    let (status, _, got) = e.dav(Some(&b), "GET", &format!("{coll}dinner.ics"), &[], "").await;
    assert!(status == StatusCode::OK && got.contains("SUMMARY:Dinner"));
    let (status, _, body) = e.dav(Some(&b), "PUT", &format!("{coll}bob.ics"), &[], &event("bob@x", "20270302T170000Z", "Bob's")).await;
    assert!(status == StatusCode::FORBIDDEN && body.contains("need-privileges"), "{status} {body}");
    assert_eq!(e.dav(Some(&b), "DELETE", &format!("{coll}dinner.ics"), &[], "").await.0, StatusCode::FORBIDDEN);
    assert_eq!(e.dav(Some(&b), "DELETE", &coll, &[], "").await.0, StatusCode::FORBIDDEN, "a member does not delete the calendar");
    // Carol, no member: the share is not there for her, under any path.
    assert_eq!(e.dav(Some(&c), "PROPFIND", &format!("/dav/calendars/carol@example.com/s-{share}/"), &[("depth", "0")], "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(Some(&c), "GET", &format!("{coll}dinner.ics"), &[], "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(Some(&b), "PROPFIND", &format!("/dav/calendars/bob@example.com/{fam_uid}/"), &[("depth", "0")], "").await.0, StatusCode::NOT_FOUND, "the owner's uid is no path for a member");

    // Write: bob adds an event, alice sees it as his; the organizer rule holds.
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{fam}/members/{share}"), Some(json!({ "role": "write" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", &coll, &[("depth", "0")], PROPS).await;
    assert!(body.contains("<D:write-content/>"), "{body}");
    assert_eq!(e.dav(Some(&b), "PUT", &format!("{coll}bob.ics"), &[], &event("bob@x", "20270302T170000Z", "Bob's")).await.0, StatusCode::CREATED);
    let (_, _, got) = e.dav(Some(&a), "GET", &alice_res("bob.ics"), &[], "").await;
    assert!(got.contains("SUMMARY:Bob's"), "in alice's calendar: {got}");
    let hash = e.alice.1.clone();
    let made_by: String = crate::db::pool::with_user_db(&e.services.db_pool_manager, &hash, |c| {
        c.query_row("SELECT created_by FROM calendar_events WHERE uid = 'bob@x'", [], |r| r.get(0)).map_err(|x| x.to_string())
    })
    .await
    .unwrap();
    assert_eq!(made_by, BOB);
    // Alice's meeting with a guest: bob may rename it, not move it or delete it.
    assert_eq!(e.dav(Some(&a), "PUT", &alice_res("meet.ics"), &[], &with_guest("meet@x", "20270303T090000Z", "Meeting")).await.0, StatusCode::CREATED);
    let (status, _, body) = e.dav(Some(&b), "PUT", &format!("{coll}meet.ics"), &[], &with_guest("meet@x", "20270303T100000Z", "Meeting")).await;
    assert!(status == StatusCode::FORBIDDEN && body.contains("scheduling-object-change"), "{status} {body}");
    assert_eq!(e.dav(Some(&b), "PUT", &format!("{coll}meet.ics"), &[], &with_guest("meet@x", "20270303T090000Z", "Meeting (room 2)")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(e.dav(Some(&b), "DELETE", &format!("{coll}meet.ics"), &[], "").await.0, StatusCode::FORBIDDEN);
    // Bob's own meeting: alice (the owner) cannot move it either.
    assert_eq!(e.dav(Some(&b), "PUT", &format!("{coll}bobmeet.ics"), &[], &with_guest("bobmeet@x", "20270304T090000Z", "Bob's meeting")).await.0, StatusCode::CREATED);
    assert_eq!(e.dav(Some(&a), "PUT", &alice_res("bobmeet.ics"), &[], &with_guest("bobmeet@x", "20270304T110000Z", "Bob's meeting")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(e.dav(Some(&b), "DELETE", &format!("{coll}bobmeet.ics"), &[], "").await.0, StatusCode::NO_CONTENT);
    // A member's colour is his own.
    let patch = r#"<D:propertyupdate xmlns:D="DAV:" xmlns:A="http://apple.com/ns/ical/"><D:set><D:prop><A:calendar-color>#EF4444FF</A:calendar-color></D:prop></D:set></D:propertyupdate>"#;
    let (status, _, body) = e.dav(Some(&b), "PROPPATCH", &coll, &[], patch).await;
    assert!(status == StatusCode::MULTI_STATUS && body.contains("200 OK"), "{body}");
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", &coll, &[("depth", "0")], PROPS).await;
    assert!(body.contains("#EF4444FF"), "{body}");
    let (_, _, body) = e.dav(Some(&a), "PROPFIND", &format!("/dav/calendars/alice@example.com/{fam_uid}/"), &[("depth", "0")], PROPS).await;
    assert!(body.contains("#22C55EFF"), "alice's stays green: {body}");
    let rename = r#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>Mine now</D:displayname></D:prop></D:set></D:propertyupdate>"#;
    let (_, _, body) = e.dav(Some(&b), "PROPPATCH", &coll, &[], rename).await;
    assert!(body.contains("403 Forbidden"), "{body}");

    // Removed: the next request finds nothing.
    let (status, _) = e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{fam}/members/{share}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(e.dav(Some(&b), "PROPFIND", &coll, &[("depth", "0")], PROPS).await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(Some(&b), "GET", &format!("{coll}dinner.ics"), &[], "").await.0, StatusCode::NOT_FOUND);
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", "/dav/calendars/bob@example.com/", &[("depth", "1")], PROPS).await;
    assert!(!body.contains(&share), "{body}");
}

#[tokio::test]
async fn calendars_are_made_renamed_and_deleted_from_a_client() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let home = "/dav/calendars/alice@example.com/";
    let body = r#"<C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:A="http://apple.com/ns/ical/"><D:set><D:prop><D:displayname>Trips</D:displayname><A:calendar-color>#14B8A6FF</A:calendar-color><C:supported-calendar-component-set><C:comp name="VEVENT"/><C:comp name="VTODO"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#;
    let name = "5B2D9C1A-1111-4222-8333-444455556666";
    assert_eq!(e.dav(Some(&a), "MKCALENDAR", &format!("{home}{name}/"), &[], body).await.0, StatusCode::CREATED);
    assert_eq!(e.dav(Some(&a), "MKCALENDAR", &format!("{home}{name}/"), &[], body).await.0, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(e.dav(Some(&a), "MKCALENDAR", &format!("{home}s-abc/"), &[], body).await.0, StatusCode::FORBIDDEN);
    let plain = r#"<D:mkcol xmlns:D="DAV:"><D:set><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:set></D:mkcol>"#;
    assert_eq!(e.dav(Some(&a), "MKCOL", &format!("{home}folder/"), &[], plain).await.0, StatusCode::FORBIDDEN);
    let (status, v) = e.call(&e.alice, "GET", "/api/calendar/calendars", None).await;
    assert_eq!(status, StatusCode::OK);
    let trips = v["own"].as_array().unwrap().iter().find(|c| c["name"] == "Trips").cloned().expect("made");
    assert_eq!(trips["color"], "teal");
    let patch = r#"<D:propertyupdate xmlns:D="DAV:" xmlns:A="http://apple.com/ns/ical/"><D:set><D:prop><D:displayname>Travel</D:displayname><A:calendar-order>7</A:calendar-order><X:other xmlns:X="urn:x">kept? no</X:other></D:prop></D:set></D:propertyupdate>"#;
    let (status, _, out) = e.dav(Some(&a), "PROPPATCH", &format!("{home}{name}/"), &[], patch).await;
    assert!(status == StatusCode::MULTI_STATUS && out.contains("200 OK") && !out.contains("403"), "{out}");
    let (_, v) = e.call(&e.alice, "GET", "/api/calendar/calendars", None).await;
    assert!(v["own"].as_array().unwrap().iter().any(|c| c["name"] == "Travel"), "{v}");
    let bad = r#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>X</D:displayname><D:getetag>1</D:getetag></D:prop></D:set></D:propertyupdate>"#;
    let (_, _, out) = e.dav(Some(&a), "PROPPATCH", &format!("{home}{name}/"), &[], bad).await;
    assert!(out.contains("403 Forbidden") && out.contains("424 Failed Dependency"), "{out}");
    let (_, v) = e.call(&e.alice, "GET", "/api/calendar/calendars", None).await;
    assert!(v["own"].as_array().unwrap().iter().any(|c| c["name"] == "Travel"), "unchanged: {v}");

    assert_eq!(e.dav(Some(&a), "DELETE", &format!("{home}{name}/"), &[], "").await.0, StatusCode::NO_CONTENT);
    assert_eq!(e.dav(Some(&a), "PROPFIND", &format!("{home}{name}/"), &[("depth", "0")], "").await.0, StatusCode::NOT_FOUND);
    let default = e.uid_of(&e.alice, 1).await;
    assert_eq!(e.dav(Some(&a), "DELETE", &format!("{home}{default}/"), &[], "").await.0, StatusCode::FORBIDDEN, "not the default");
}

#[tokio::test]
async fn off_in_the_demo_and_when_switched_off() {
    let e = env_with(|c| c.caldav_server_enabled = false).await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    assert_eq!(e.dav(Some(&a), "PROPFIND", "/dav/calendars/alice@example.com/", &[("depth", "0")], "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(None, "PROPFIND", "/.well-known/caldav", &[], "").await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(None, "OPTIONS", "/dav/", &[], "").await.0, StatusCode::NOT_FOUND, "nothing at /dav/ without Files either");
    e.services.admin.stamp_ago(&e.alice.0.1, std::time::Duration::from_secs(1));
    let (status, v) = e.call(&e.alice, "POST", "/api/tokens", Some(json!({ "name": "Phone", "scope": "calendar:dav" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");

    let e = env_with(|c| c.demo.mode = true).await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    for (method, uri) in [("PROPFIND", "/dav/calendars/alice@example.com/"), ("GET", "/.well-known/caldav"), ("OPTIONS", "/dav/")] {
        let status = e.dav(Some(&a), method, uri, &[("depth", "0")], "").await.0;
        assert!(matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN), "{method} {uri}: {status}");
    }
}

#[tokio::test]
async fn what_rave_does_not_model_survives_a_round_trip() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/series.ics");
    let obj = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\n\
BEGIN:VEVENT\r\nUID:series@x\r\nDTSTAMP:20261201T100000Z\r\nDTSTART;TZID=Europe/Stockholm:20270104T090000\r\nDTEND;TZID=Europe/Stockholm:20270104T093000\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=10\r\nRDATE;TZID=Europe/Stockholm:20270107T090000\r\nEXDATE;TZID=Europe/Stockholm:20270111T090000\r\nSUMMARY:Standup\r\nCATEGORIES:Work\r\nATTACH:https://example.com/agenda.pdf\r\nX-CUSTOM;X-PARAM=1:value\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT5M\r\nDESCRIPTION:a\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-P1D\r\nDESCRIPTION:b\r\nEND:VALARM\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:series@x\r\nDTSTAMP:20261201T100000Z\r\nRECURRENCE-ID;TZID=Europe/Stockholm:20270118T090000\r\nDTSTART;TZID=Europe/Stockholm:20270118T100000\r\nDTEND;TZID=Europe/Stockholm:20270118T103000\r\nSUMMARY:Standup (late)\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let (status, h, _) = e.dav(Some(&a), "PUT", &res, &[], obj).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(etag(&h).is_some());
    assert_eq!(e.dav(Some(&a), "GET", &res, &[], "").await.2, obj);
    // The web shows the series, the moved occurrence and not the removed one.
    let (_, v) = e.call(&e.alice, "GET", "/api/calendar/events?start=2027-01-01T00:00:00&end=2027-01-31T00:00:00", None).await;
    let starts: Vec<&str> = v["events"].as_array().unwrap().iter().filter(|x| x["title"].as_str().unwrap().starts_with("Standup")).map(|x| x["start_time"].as_str().unwrap()).collect();
    assert!(starts.contains(&"2027-01-04T09:00:00") && starts.contains(&"2027-01-18T10:00:00") && !starts.contains(&"2027-01-11T09:00:00"), "{starts:?}");
    assert!(starts.contains(&"2027-01-07T09:00:00"), "the RDATE: {starts:?}");
    let master = v["events"].as_array().unwrap().iter().find(|x| x["start_time"] == "2027-01-25T09:00:00").cloned().unwrap();
    // A web change to the whole series (the place): everything else stays.
    let id = master["series_id"].as_str().unwrap();
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{id}?scope=all"), Some(json!({ "location": "Room 4" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, _, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    for kept in ["LOCATION:Room 4", "RDATE;TZID=Europe/Stockholm:20270107T090000", "CATEGORIES:Work", "ATTACH:https://example.com/agenda.pdf", "X-CUSTOM;X-PARAM=1:value", "TRIGGER:-P1D", "TRIGGER:-PT5M", "SUMMARY:Standup (late)", "RRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=10"] {
        assert!(got.contains(kept), "{kept} lost:\n{got}");
    }
}

#[tokio::test]
async fn rdate_occurrences_from_a_phone_are_listed_opened_and_found() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/clinic.ics");
    // An appointment series as Apple Calendar writes one: no rule, extra dates.
    let obj = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\n\
BEGIN:VEVENT\r\nUID:clinic@x\r\nDTSTAMP:20261201T100000Z\r\nDTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDTEND;TZID=Europe/Stockholm:20270301T100000\r\n\
RDATE;TZID=Europe/Stockholm:20270315T140000,20270322T090000\r\nRDATE;VALUE=PERIOD:20270324T080000Z/PT2H\r\nEXDATE;TZID=Europe/Stockholm:20270322T090000\r\nSUMMARY:Clinic\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[], obj).await.0, StatusCode::CREATED);

    let (_, v) = e.call(&e.alice, "GET", "/api/calendar/events?start=2027-03-10T00:00:00&end=2027-03-31T00:00:00", None).await;
    let shown: Vec<(&str, &str)> = v["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["title"] == "Clinic")
        .map(|x| (x["start_time"].as_str().unwrap(), x["end_time"].as_str().unwrap()))
        .collect();
    assert_eq!(shown, [("2027-03-15T14:00:00", "2027-03-15T15:00:00"), ("2027-03-24T09:00:00", "2027-03-24T11:00:00")]);
    let id = v["events"].as_array().unwrap().iter().find(|x| x["start_time"] == "2027-03-15T14:00:00").unwrap()["id"].as_str().unwrap().to_string();
    let (status, one) = e.call(&e.alice, "GET", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!((status, one["start_time"].as_str()), (StatusCode::OK, Some("2027-03-15T14:00:00")), "{one}");

    // A time-range query finds the resource by an RDATE occurrence alone.
    let query = r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="20270315T000000Z" end="20270316T000000Z"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#;
    let (status, _, body) = e.dav(Some(&a), "REPORT", &format!("/dav/calendars/alice@example.com/{uid}/"), &[("depth", "1")], query).await;
    assert_eq!(status, StatusCode::MULTI_STATUS);
    assert!(hrefs(&body).0.iter().any(|h| h.ends_with("/clinic.ics")), "{body}");
}

/// The outgoing iTIP log of a user: (method, recipients).
fn itip_sent(e: &Env, hash: &str) -> Vec<(String, i64)> {
    let conn = test_open_db(&e._t.data, hash);
    conn.prepare("SELECT method, recipients FROM itip_log WHERE direction = 'out' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The users' mail logins kept (as for agents): invitations can go out.
fn keep_logins(e: &mut Env) {
    let (host, port, tls) = (e.services.config.imap_host.clone().unwrap_or_default(), e.services.config.imap_port, e.services.config.tls_enabled);
    let logins = [(e.alice.1.clone(), ALICE), (e.bob.1.clone(), BOB), (e.carol.1.clone(), CAROL)];
    e.services.mcp = std::sync::Arc::new(crate::mcp::McpState::new(std::sync::Arc::new(move |hash: &str| {
        logins.iter().find(|(h, _)| h == hash).map(|(_, login)| crate::imap::client::ImapCredentials {
            host: host.clone(),
            port,
            tls,
            email: (*login).into(),
            password: "secret".into(),
        })
    })));
    e.services.smtp_client = std::sync::Arc::new(crate::smtp::client::mock::MockSmtpClient::new());
    e.app = create_router(e.services.clone());
}

#[tokio::test]
async fn meetings_from_a_phone_are_sent_by_rave_with_a_schedule_status() {
    let mut e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = |n: &str| format!("/dav/calendars/alice@example.com/{uid}/{n}");
    // Without a kept mail login the invitations wait (held_invitations_* below).
    keep_logins(&mut e);
    let (status, h, _) = e.dav(Some(&a), "PUT", &res("m2.ics"), &[], &with_guest("m2@x", "20270311T090000Z", "Planning")).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(etag(&h).is_none());
    let (_, h, got) = e.dav(Some(&a), "GET", &res("m2.ics"), &[], "").await;
    assert!(got.contains("SCHEDULE-STATUS=1.1") && got.contains("SUMMARY:Planning"), "{got}");
    assert_eq!(itip_sent(&e, &e.alice.1), [("REQUEST".to_string(), 1)]);
    // The phone moves it (raising SEQUENCE): an update; the same object again: nothing.
    let moved = got.replace("20270311T090000Z", "20270311T100000Z").replace("DTSTAMP:", "SEQUENCE:1\r\nDTSTAMP:");
    let tag = etag(&h).unwrap();
    assert_eq!(e.dav(Some(&a), "PUT", &res("m2.ics"), &[("if-match", &tag)], &moved).await.0, StatusCode::NO_CONTENT);
    assert_eq!(itip_sent(&e, &e.alice.1).len(), 2);
    let (_, _, now) = e.dav(Some(&a), "GET", &res("m2.ics"), &[], "").await;
    assert_eq!(e.dav(Some(&a), "PUT", &res("m2.ics"), &[], &now).await.0, StatusCode::NO_CONTENT);
    assert_eq!(itip_sent(&e, &e.alice.1).len(), 2, "no change, no mail");
    // Deleted: a cancellation, unless the client says Schedule-Reply: F.
    assert_eq!(e.dav(Some(&a), "DELETE", &res("m2.ics"), &[], "").await.0, StatusCode::NO_CONTENT);
    assert_eq!(itip_sent(&e, &e.alice.1).last().unwrap().0, "CANCEL");
    assert_eq!(e.dav(Some(&a), "PUT", &res("m3.ics"), &[], &with_guest("m3@x", "20270312T090000Z", "Quiet")).await.0, StatusCode::CREATED);
    let n = itip_sent(&e, &e.alice.1).len();
    assert_eq!(e.dav(Some(&a), "DELETE", &res("m3.ics"), &[("schedule-reply", "F")], "").await.0, StatusCode::NO_CONTENT);
    assert_eq!(itip_sent(&e, &e.alice.1).len(), n);
    // Someone else's meeting: Rave sends nothing for it.
    let theirs = with_guest("m4@x", "20270313T090000Z", "Theirs").replace("ORGANIZER:mailto:alice@example.com", "ORGANIZER:mailto:dave@example.org");
    assert_eq!(e.dav(Some(&a), "PUT", &res("m4.ics"), &[], &theirs).await.0, StatusCode::CREATED);
    assert_eq!(itip_sent(&e, &e.alice.1).len(), n);

    // A member organizes a meeting in a shared calendar: sent from the member's account.
    let (fam, _) = e.new_calendar(&e.alice, "Family").await;
    let share = e.share(fam, BOB, "write").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let bobs = with_guest("m5@x", "20270314T090000Z", "Bob's party").replace("ORGANIZER:mailto:alice@example.com", "ORGANIZER:mailto:bob@example.com");
    let (status, _, _) = e.dav(Some(&b), "PUT", &format!("/dav/calendars/bob@example.com/s-{share}/m5.ics"), &[], &bobs).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(itip_sent(&e, &e.bob.1), [("REQUEST".to_string(), 1)]);
    assert_eq!(itip_sent(&e, &e.alice.1).len(), n, "not from the owner");
}

/// The outgoing iTIP log of a user with outcomes: (method, recipients, outcome).
fn itip_out(e: &Env, hash: &str) -> Vec<(String, i64, String)> {
    let conn = test_open_db(&e._t.data, hash);
    conn.prepare("SELECT method, recipients, outcome FROM itip_log WHERE direction = 'out' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn outcomes(e: &Env, hash: &str) -> Vec<String> {
    itip_out(e, hash).into_iter().map(|r| r.2).collect()
}

/// The SCHEDULE-STATUS of a guest's ATTENDEE line in an object.
fn schedule_status(object: &str, guest: &str) -> String {
    let unfolded = object.replace("\r\n ", "");
    let line = unfolded.lines().find(|l| l.starts_with("ATTENDEE") && l.ends_with(guest)).unwrap_or_else(|| panic!("{guest}: {object}"));
    line.split(';').find_map(|p| p.strip_prefix("SCHEDULE-STATUS=")).map(|p| p.split(':').next().unwrap().to_string()).unwrap_or_default()
}

/// The guest's SCHEDULE-STATUS as the phone gets the object.
async fn status_on_phone(e: &Env, auth: &str, res: &str) -> String {
    let (status, _, got) = e.dav(Some(auth), "GET", res, &[], "").await;
    assert_eq!(status, StatusCode::OK, "{got}");
    schedule_status(&got, "mailto:guest@example.org")
}

/// The user's activity log entries about invitations: (outcome, error code).
fn invitation_activity(e: &Env, hash: &str) -> Vec<(String, Option<String>)> {
    let conn = test_open_db(&e._t.data, hash);
    conn.prepare("SELECT outcome, error_code FROM activity_log WHERE kind = 'invitations' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[tokio::test]
async fn held_invitations_wait_for_the_next_sign_in_with_only_the_latest_state() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = |n: &str| format!("/dav/calendars/alice@example.com/{uid}/{n}");
    // No kept mail login (the web app was not used lately): the invitation
    // waits, and the phone sees it pending.
    let (status, h, _) = e.dav(Some(&a), "PUT", &res("m1.ics"), &[], &with_guest("m1@x", "20270310T090000Z", "Review")).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(etag(&h).is_none(), "the object changed on the server");
    assert_eq!(status_on_phone(&e, &a, &res("m1.ics")).await, "1.0");
    assert_eq!(itip_out(&e, &e.alice.1), [("REQUEST".to_string(), 1, "held".to_string())]);
    let (_, outbox) = e.call(&e.alice, "GET", "/api/outbox", None).await;
    assert_eq!(outbox["entries"].as_array().map(Vec::len), Some(0), "not in the Outbox: {outbox}");

    // Changed twice more on the phone while waiting: one message, the latest.
    for title in ["Review (agenda)", "Review (final)"] {
        let (_, _, got) = e.dav(Some(&a), "GET", &res("m1.ics"), &[], "").await;
        let summary = got.lines().find(|l| l.starts_with("SUMMARY:")).unwrap().trim_end_matches('\r').to_string();
        let changed = got.replace(&summary, &format!("SUMMARY:{title}"));
        assert_eq!(e.dav(Some(&a), "PUT", &res("m1.ics"), &[], &changed).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(outcomes(&e, &e.alice.1), ["superseded", "superseded", "held"]);
    let conn = test_open_db(&e._t.data, &e.alice.1);
    let (state, part): (String, String) = conn.query_row("SELECT state, calendar FROM outbox", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(state, "held");
    assert!(part.contains("SUMMARY:Review (final)") && !part.contains("SCHEDULE-STATUS"), "{part}");
    // A meeting made and deleted on the phone while waiting: nothing at all.
    assert_eq!(e.dav(Some(&a), "PUT", &res("m2.ics"), &[], &with_guest("m2@x", "20270311T090000Z", "Gone")).await.0, StatusCode::CREATED);
    assert_eq!(e.dav(Some(&a), "DELETE", &res("m2.ics"), &[], "").await.0, StatusCode::NO_CONTENT);
    assert_eq!(outcomes(&e, &e.alice.1), ["superseded", "superseded", "held", "superseded"]);

    // Opening the calendar signed in: it goes, and the notice says so.
    let (status, v) = e.call(&e.alice, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!((v["sent"].as_i64(), v["waiting"].as_i64(), v["expired"].as_i64()), (Some(1), Some(0), Some(0)), "{v}");
    assert!(v["at"].as_i64().unwrap() > 0);
    assert_eq!(outcomes(&e, &e.alice.1), ["superseded", "superseded", "released", "superseded"]);
    assert_eq!(status_on_phone(&e, &a, &res("m1.ics")).await, "1.1");
    let activity: Vec<String> = invitation_activity(&e, &e.alice.1).into_iter().map(|r| r.0).collect();
    assert_eq!(activity.last().map(String::as_str), Some("ok"), "{activity:?}");
    assert!(activity.iter().any(|o| o == "waiting"), "{activity:?}");
    // Nothing left: the next visit sends nothing more.
    let (_, v) = e.call(&e.alice, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!(v["waiting"].as_i64(), Some(0));
    assert_eq!(outcomes(&e, &e.alice.1).iter().filter(|o| *o == "released").count(), 1);
}

#[tokio::test]
async fn held_invitations_go_out_when_the_user_signs_in() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/m.ics");
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[], &with_guest("m@x", "20270310T090000Z", "Review")).await.0, StatusCode::CREATED);
    assert_eq!(outcomes(&e, &e.alice.1), ["held"]);
    // The app asks for its session right after signing in.
    let (status, _) = e.call(&e.alice, "GET", "/api/auth/session", None).await;
    assert_eq!(status, StatusCode::OK);
    for _ in 0..100 {
        if outcomes(&e, &e.alice.1) == ["released"] {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(outcomes(&e, &e.alice.1), ["released"]);
    assert_eq!(status_on_phone(&e, &a, &res).await, "1.1");
}

#[tokio::test]
async fn held_invitations_expire_after_fourteen_days() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/m.ics");
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[], &with_guest("m@x", "20270310T090000Z", "Review")).await.0, StatusCode::CREATED);
    let conn = test_open_db(&e._t.data, &e.alice.1);
    conn.execute("UPDATE itip_log SET at = at - 15 * 86400", []).unwrap();
    let (_, v) = e.call(&e.alice, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!((v["sent"].as_i64(), v["expired"].as_i64()), (Some(0), Some(1)), "{v}");
    assert_eq!(outcomes(&e, &e.alice.1), ["expired"]);
    assert_eq!(status_on_phone(&e, &a, &res).await, "5.1");
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    assert_eq!(invitation_activity(&e, &e.alice.1).last().cloned(), Some(("failed".to_string(), Some("CALENDAR_INVITES_EXPIRED".to_string()))));
}

#[tokio::test]
async fn a_members_held_meeting_goes_only_while_the_share_allows_changes() {
    let e = env().await;
    let (fam, _) = e.new_calendar(&e.alice, "Family").await;
    let share = e.share(fam, BOB, "write").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let res = |n: &str| format!("/dav/calendars/bob@example.com/s-{share}/{n}");
    let bobs = |uid: &str| with_guest(uid, "20270314T090000Z", "Bob's party").replace("ORGANIZER:mailto:alice@example.com", "ORGANIZER:mailto:bob@example.com");
    // Held for bob (the organizer), not for the owner; the owner's object says pending.
    assert_eq!(e.dav(Some(&b), "PUT", &res("m5.ics"), &[], &bobs("m5@x")).await.0, StatusCode::CREATED);
    assert_eq!(outcomes(&e, &e.bob.1), ["held"]);
    assert!(itip_out(&e, &e.alice.1).is_empty());
    assert_eq!(status_on_phone(&e, &b, &res("m5.ics")).await, "1.0");
    let (_, v) = e.call(&e.bob, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!(v["sent"].as_i64(), Some(1), "{v}");
    assert_eq!(status_on_phone(&e, &b, &res("m5.ics")).await, "1.1");

    // Another one waits; meanwhile the owner makes bob a reader: it is dropped.
    assert_eq!(e.dav(Some(&b), "PUT", &res("m6.ics"), &[], &bobs("m6@x")).await.0, StatusCode::CREATED);
    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{fam}/members/{share}"), Some(json!({ "role": "read" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, v) = e.call(&e.bob, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!((v["sent"].as_i64(), v["expired"].as_i64()), (Some(1), Some(1)), "the earlier one within the hour, and this one: {v}");
    assert_eq!(outcomes(&e, &e.bob.1), ["released", "dropped"]);
    let owner = test_open_db(&e._t.data, &e.alice.1);
    let raw: String = owner.query_row("SELECT raw_ical FROM calendar_events WHERE uid = 'm6@x'", [], |r| r.get(0)).unwrap();
    assert_eq!(schedule_status(&raw, "mailto:guest@example.org"), "3.8");
}

#[tokio::test]
async fn a_members_held_meeting_waits_while_the_owner_is_unavailable() {
    let e = env().await;
    let (fam, _) = e.new_calendar(&e.alice, "Family").await;
    let share = e.share(fam, BOB, "write").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let res = format!("/dav/calendars/bob@example.com/s-{share}/m7.ics");
    let bobs = with_guest("m7@x", "20270314T090000Z", "Bob's party").replace("ORGANIZER:mailto:alice@example.com", "ORGANIZER:mailto:bob@example.com");
    assert_eq!(e.dav(Some(&b), "PUT", &res, &[], &bobs).await.0, StatusCode::CREATED);
    assert_eq!(outcomes(&e, &e.bob.1), ["held"]);
    let set_disabled = |at: Option<i64>| {
        let (alice, db) = (e.alice.1.clone(), e.services.server_db.clone());
        async move {
            crate::db::server::with_server_db(&db, move |c| {
                c.execute("UPDATE users SET disabled_at = ?2 WHERE user_hash = ?1", rusqlite::params![alice, at]).map(|_| ()).map_err(|e| e.to_string())
            })
            .await
            .unwrap()
        }
    };
    // The owner's account is disabled for a while: the share is not revoked, it waits.
    set_disabled(Some(5)).await;
    let (_, v) = e.call(&e.bob, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!((v["sent"].as_i64(), v["expired"].as_i64(), v["waiting"].as_i64()), (Some(0), Some(0), Some(1)), "{v}");
    assert_eq!(outcomes(&e, &e.bob.1), ["held"]);
    set_disabled(None).await;
    let (_, v) = e.call(&e.bob, "POST", "/api/calendar/scheduling/held", None).await;
    assert_eq!(v["sent"].as_i64(), Some(1), "{v}");
    assert_eq!(outcomes(&e, &e.bob.1), ["released"]);
}

/// What a REPLY by mail leaves (`scheduling::incoming`): a guest's answer.
fn answered(e: &Env, uid: &str, answers: &str) {
    let conn = test_open_db(&e._t.data, &e.alice.1);
    let n = conn.execute("UPDATE calendar_events SET guest_status = ?2 WHERE uid = ?1 AND series_id IS NULL", [uid, answers]).unwrap();
    assert_eq!(n, 1);
}

fn partstat_of(object: &str, guest: &str) -> String {
    let unfolded = object.replace("\r\n ", "");
    let line = unfolded.lines().find(|l| l.starts_with("ATTENDEE") && l.ends_with(guest)).unwrap_or_else(|| panic!("{guest}: {object}"));
    line.split(';').find_map(|p| p.strip_prefix("PARTSTAT=")).map(|p| p.split(':').next().unwrap().to_string()).unwrap_or_else(|| "NEEDS-ACTION".into())
}

#[tokio::test]
async fn the_organizers_phone_sees_the_guests_answers() {
    let mut e = env().await;
    keep_logins(&mut e);
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let uid = e.uid_of(&e.alice, 1).await;
    let res = format!("/dav/calendars/alice@example.com/{uid}/m.ics");
    let two = with_guest("m@x", "20270310T090000Z", "Review").replace("ATTENDEE", "ATTENDEE;CN=Other:mailto:other@example.org\r\nATTENDEE");
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[], &two).await.0, StatusCode::CREATED);
    let (_, h, sent) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert_eq!(partstat_of(&sent, "mailto:guest@example.org"), "NEEDS-ACTION");
    let before = etag(&h).unwrap();

    // The guest accepts by mail: the phone finds a new ETag and the answer.
    answered(&e, "m@x", r#"{"guest@example.org":{"partstat":"ACCEPTED","dtstamp":"20270301T100000Z"}}"#);
    let (_, h, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert_ne!(etag(&h).unwrap(), before);
    assert_eq!(partstat_of(&got, "mailto:guest@example.org"), "ACCEPTED", "{got}");
    assert_eq!(partstat_of(&got, "mailto:other@example.org"), "NEEDS-ACTION");
    let multiget = format!(
        r#"<?xml version="1.0"?><C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-data/></D:prop><D:href>{res}</D:href></C:calendar-multiget>"#
    );
    let (_, _, rep) = e.dav(Some(&a), "REPORT", &format!("/dav/calendars/alice@example.com/{uid}/"), &[("depth", "1")], &multiget).await;
    assert!(rep.contains("PARTSTAT=ACCEPTED;SCHEDULE-STATUS=1.1:mailto:guest@example.org"), "{rep}");

    // The phone renames it (sending its copy back): the answer stays.
    let tag = etag(&h).unwrap();
    let renamed = got.replace("SUMMARY:Review", "SUMMARY:Review (agenda)");
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[("if-match", &tag)], &renamed).await.0, StatusCode::NO_CONTENT);
    let (_, _, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert!(got.contains("SUMMARY:Review (agenda)"), "{got}");
    assert_eq!(partstat_of(&got, "mailto:guest@example.org"), "ACCEPTED", "{got}");

    // A guest taken off: their answer goes with them.
    answered(&e, "m@x", r#"{"guest@example.org":{"partstat":"ACCEPTED"},"other@example.org":{"partstat":"DECLINED"}}"#);
    let (_, _, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert_eq!(partstat_of(&got, "mailto:other@example.org"), "DECLINED", "{got}");
    let without_other = got.replace("\r\n ", "").lines().filter(|l| !l.ends_with("mailto:other@example.org")).collect::<Vec<_>>().join("\r\n") + "\r\n";
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[], &without_other).await.0, StatusCode::NO_CONTENT);
    let stored: Option<String> = test_open_db(&e._t.data, &e.alice.1)
        .query_row("SELECT guest_status FROM calendar_events WHERE uid = 'm@x'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored.as_deref(), Some(r#"{"guest@example.org":{"partstat":"ACCEPTED"}}"#));
    let (_, _, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert!(!got.contains("other@example.org"), "{got}");

    // A new time: everyone is asked again, even though the phone's copy still says ACCEPTED.
    let moved = got.replace("20270310T090000Z", "20270310T100000Z").replace("DTSTAMP:", "SEQUENCE:1\r\nDTSTAMP:");
    assert!(moved.contains("PARTSTAT=ACCEPTED"));
    assert_eq!(e.dav(Some(&a), "PUT", &res, &[], &moved).await.0, StatusCode::NO_CONTENT);
    let (_, _, got) = e.dav(Some(&a), "GET", &res, &[], "").await;
    assert_eq!(partstat_of(&got, "mailto:guest@example.org"), "NEEDS-ACTION", "{got}");
    let conn = test_open_db(&e._t.data, &e.alice.1);
    let stored: Option<String> = conn.query_row("SELECT guest_status FROM calendar_events WHERE uid = 'm@x'", [], |r| r.get(0)).unwrap();
    assert_eq!(stored, None);

    // Someone else's meeting (Rave sent nothing): the object says what it says.
    let theirs = with_guest("t@x", "20270311T090000Z", "Theirs")
        .replace("ORGANIZER:mailto:alice@example.com", "ORGANIZER:mailto:dave@example.org")
        .replace("ATTENDEE;PARTSTAT=NEEDS-ACTION", "ATTENDEE;PARTSTAT=TENTATIVE");
    let other = format!("/dav/calendars/alice@example.com/{uid}/t.ics");
    assert_eq!(e.dav(Some(&a), "PUT", &other, &[], &theirs).await.0, StatusCode::CREATED);
    let (_, _, got) = e.dav(Some(&a), "GET", &other, &[], "").await;
    assert_eq!(partstat_of(&got, "mailto:guest@example.org"), "TENTATIVE", "{got}");
}

// ---------------------------------------------------------------------------
// Free/busy (#20)
// ---------------------------------------------------------------------------

fn vevent(uid: &str, lines: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T100000Z\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n")
}

fn fb_query(start: &str, end: &str) -> String {
    format!(r#"<?xml version="1.0"?><C:free-busy-query xmlns:C="urn:ietf:params:xml:ns:caldav"><C:time-range start="{start}" end="{end}"/></C:free-busy-query>"#)
}

/// The FREEBUSY lines of a VFREEBUSY.
fn freebusy_lines(body: &str) -> Vec<String> {
    body.lines().map(|l| l.trim_end_matches('\r')).filter(|l| l.starts_with("FREEBUSY")).map(str::to_string).collect()
}

/// What no free/busy answer may carry: the events' words, ids and guests.
fn assert_times_only(body: &str) {
    for leak in ["Secret", "SUMMARY", "LOCATION", "DESCRIPTION", "ATTENDEE:mailto:guest", "weekly@x", "trip@x", "maybe@x", "RRULE", "guest@example.org"] {
        assert!(!body.contains(leak), "{leak} leaked: {body}");
    }
}

/// Alice's "Family" calendar with a weekly meeting in Stockholm time (also
/// one in summer time), an opaque trip, a birthday (all-day: free), a
/// transparent hour, a tentative half hour and a cancelled one.
async fn busy_family(e: &Env, a: &str) -> (i64, String) {
    let (fam, fam_uid) = e.new_calendar(&e.alice, "Family").await;
    let put = |name: &'static str, body: String| {
        let uri = format!("/dav/calendars/alice@example.com/{fam_uid}/{name}");
        async move {
            let (status, _, b) = e.dav(Some(a), "PUT", &uri, &[], &body).await;
            assert_eq!(status, StatusCode::CREATED, "{name}: {b}");
        }
    };
    put("weekly.ics", vevent("weekly@x", "DTSTART;TZID=Europe/Stockholm:20270104T090000\r\nDTEND;TZID=Europe/Stockholm:20270104T100000\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Secret standup\r\nLOCATION:Secret room\r\nORGANIZER:mailto:alice@example.com\r\nATTENDEE:mailto:guest@example.org\r\n")).await;
    put("summer.ics", vevent("summer@x", "DTSTART;TZID=Europe/Stockholm:20270705T090000\r\nDTEND;TZID=Europe/Stockholm:20270705T100000\r\nSUMMARY:Secret summer\r\n")).await;
    put("trip.ics", vevent("trip@x", "DTSTART;VALUE=DATE:20270106\r\nDTEND;VALUE=DATE:20270108\r\nTRANSP:OPAQUE\r\nSUMMARY:Secret trip\r\n")).await;
    put("bday.ics", vevent("bday@x", "DTSTART;VALUE=DATE:20270107\r\nDTEND;VALUE=DATE:20270108\r\nSUMMARY:Secret birthday\r\n")).await;
    put("free.ics", vevent("free@x", "DTSTART:20270105T120000Z\r\nDTEND:20270105T130000Z\r\nTRANSP:TRANSPARENT\r\nSUMMARY:Secret lunch\r\n")).await;
    put("maybe.ics", vevent("maybe@x", "DTSTART:20270105T150000Z\r\nDURATION:PT30M\r\nSTATUS:TENTATIVE\r\nSUMMARY:Secret maybe\r\n")).await;
    put("off.ics", vevent("off@x", "DTSTART:20270105T170000Z\r\nDURATION:PT30M\r\nSTATUS:CANCELLED\r\nSUMMARY:Secret off\r\n")).await;
    (fam, fam_uid)
}

const JANUARY_BUSY: [&str; 5] = [
    "FREEBUSY:20270104T080000Z/20270104T090000Z",
    "FREEBUSY;FBTYPE=BUSY-TENTATIVE:20270105T150000Z/20270105T153000Z",
    "FREEBUSY:20270106T000000Z/20270108T000000Z",
    "FREEBUSY:20270111T080000Z/20270111T090000Z",
    "FREEBUSY:20270118T080000Z/20270118T090000Z",
];

#[tokio::test]
async fn free_busy_query_gives_busy_times_of_repeating_all_day_and_zoned_events() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let (_, fam_uid) = busy_family(&e, &a).await;
    let coll = format!("/dav/calendars/alice@example.com/{fam_uid}/");
    // Advertised: the report and the privilege.
    let (_, _, body) = e.dav(Some(&a), "PROPFIND", &coll, &[("depth", "0")], "").await;
    assert!(body.contains("<C:free-busy-query/>") && body.contains("<C:read-free-busy/>"), "{body}");

    let (status, h, body) = e.dav(Some(&a), "REPORT", &coll, &[("depth", "1")], &fb_query("20270101T000000Z", "20270120T000000Z")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(h["content-type"].to_str().unwrap().starts_with("text/calendar"));
    assert!(body.contains("BEGIN:VFREEBUSY\r\n") && body.contains("DTSTART:20270101T000000Z\r\nDTEND:20270120T000000Z\r\n"), "{body}");
    assert_eq!(freebusy_lines(&body), JANUARY_BUSY);
    assert_times_only(&body);
    // Cut to the range asked; summer time (UTC+2) in July.
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &fb_query("20270111T083000Z", "20270112T000000Z")).await;
    assert_eq!(freebusy_lines(&body), ["FREEBUSY:20270111T083000Z/20270111T090000Z"]);
    let (_, _, body) = e.dav(Some(&a), "REPORT", &coll, &[], &fb_query("20270701T000000Z", "20270710T000000Z")).await;
    assert_eq!(freebusy_lines(&body), ["FREEBUSY:20270705T070000Z/20270705T080000Z"]);
    // A range is required; an empty one is refused.
    let none = r#"<C:free-busy-query xmlns:C="urn:ietf:params:xml:ns:caldav"/>"#;
    assert_eq!(e.dav(Some(&a), "REPORT", &coll, &[], none).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(e.dav(Some(&a), "REPORT", &coll, &[], &fb_query("20270110T000000Z", "20270101T000000Z")).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_free_busy_member_gets_busy_times_over_caldav_and_nothing_else() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let c = e.token(&e.carol, CAROL, "calendar:dav").await;
    let (fam, fam_uid) = busy_family(&e, &a).await;
    let share = e.share(fam, BOB, "freebusy").await;
    let home = "/dav/calendars/bob@example.com/";
    let fb = format!("{home}fb-{share}/");
    let s = format!("{home}s-{share}/");

    // Not a calendar collection for him: neither listed nor reachable.
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", home, &[("depth", "1")], PROPS).await;
    assert!(!body.contains(&share) && !body.contains(&fam_uid) && !body.contains("Family"), "{body}");
    for (method, uri, body) in [
        ("PROPFIND", s.clone(), String::new()),
        ("PROPFIND", fb.clone(), String::new()),
        ("GET", format!("{s}weekly.ics"), String::new()),
        ("GET", format!("{fb}weekly.ics"), String::new()),
        ("PUT", format!("{s}bob.ics"), event("bob@x", "20270302T170000Z", "Bob's")),
        ("PUT", format!("{fb}bob.ics"), event("bob@x", "20270302T170000Z", "Bob's")),
        ("DELETE", format!("{s}weekly.ics"), String::new()),
        ("REPORT", s.clone(), fb_query("20270101T000000Z", "20270120T000000Z")),
        ("PROPPATCH", s.clone(), r#"<D:propertyupdate xmlns:D="DAV:"><D:set><D:prop><D:displayname>x</D:displayname></D:prop></D:set></D:propertyupdate>"#.to_string()),
    ] {
        let (status, _, got) = e.dav(Some(&b), method, &uri, &[("depth", "0")], &body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {got}");
        assert_times_only(&got);
    }
    assert_eq!(e.dav(Some(&b), "MKCALENDAR", &fb, &[], "").await.0, StatusCode::FORBIDDEN);
    // Other reports on the free/busy collection are refused before anything is read.
    let query = r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"/></c:comp-filter></c:filter></c:calendar-query>"#;
    let (status, _, got) = e.dav(Some(&b), "REPORT", &fb, &[], query).await;
    assert!(status == StatusCode::FORBIDDEN && got.contains("supported-report"), "{status} {got}");
    let sync = r#"<d:sync-collection xmlns:d="DAV:"><d:sync-token/><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#;
    assert_eq!(e.dav(Some(&b), "REPORT", &fb, &[], sync).await.0, StatusCode::FORBIDDEN);

    // The free-busy query: the same busy times the owner gets, nothing more.
    let (status, _, body) = e.dav(Some(&b), "REPORT", &fb, &[], &fb_query("20270101T000000Z", "20270120T000000Z")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(freebusy_lines(&body), JANUARY_BUSY);
    assert_times_only(&body);
    assert!(!body.contains("UID:") && !body.contains(&fam_uid));
    // Not Carol's, under any path.
    assert_eq!(e.dav(Some(&c), "REPORT", &format!("/dav/calendars/carol@example.com/fb-{share}/"), &[], &fb_query("20270101T000000Z", "20270120T000000Z")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(e.dav(Some(&c), "REPORT", &fb, &[], &fb_query("20270101T000000Z", "20270120T000000Z")).await.0, StatusCode::NOT_FOUND);

    // A read member may ask the same of the shared collection.
    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{fam}/members/{share}"), Some(json!({ "role": "read" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = e.dav(Some(&b), "REPORT", &s, &[], &fb_query("20270101T000000Z", "20270120T000000Z")).await;
    assert_eq!((status, freebusy_lines(&body)), (StatusCode::OK, JANUARY_BUSY.map(str::to_string).to_vec()));
    // Back to free/busy, then removed: at the next request.
    e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{fam}/members/{share}"), Some(json!({ "role": "freebusy" }))).await;
    assert_eq!(e.dav(Some(&b), "GET", &format!("{s}weekly.ics"), &[], "").await.0, StatusCode::NOT_FOUND);
    let (status, _) = e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{fam}/members/{share}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(e.dav(Some(&b), "REPORT", &fb, &[], &fb_query("20270101T000000Z", "20270120T000000Z")).await.0, StatusCode::NOT_FOUND);
}

fn fb_request(organizer: &str, attendees: &[&str]) -> String {
    let att: String = attendees.iter().map(|a| format!("ATTENDEE:mailto:{a}\r\n")).collect();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\nMETHOD:REQUEST\r\nBEGIN:VFREEBUSY\r\nUID:fbreq-1\r\nDTSTAMP:20261201T100000Z\r\n\
         DTSTART:20270101T000000Z\r\nDTEND:20270120T000000Z\r\nORGANIZER:mailto:{organizer}\r\n{att}END:VFREEBUSY\r\nEND:VCALENDAR\r\n"
    )
}

/// Each recipient of a schedule-response: (address, request-status, FREEBUSY lines).
fn schedule_answers(body: &str) -> Vec<(String, String, Vec<String>)> {
    let doc = roxmltree::Document::parse(body).unwrap_or_else(|e| panic!("{e}: {body}"));
    doc.descendants()
        .filter(|n| n.tag_name().name() == "response")
        .map(|r| {
            let text = |name: &str| r.descendants().find(|c| c.tag_name().name() == name).and_then(|c| c.text()).unwrap_or_default().to_string();
            (text("href"), text("request-status"), freebusy_lines(&text("calendar-data")))
        })
        .collect()
}

#[tokio::test]
async fn the_outbox_answers_free_busy_requests_for_logins_that_share_with_the_user() {
    let e = env().await;
    let a = e.token(&e.alice, ALICE, "calendar:dav").await;
    let b = e.token(&e.bob, BOB, "calendar:dav").await;
    let (fam, _) = busy_family(&e, &a).await;
    // Discovery: the principal names the inbox and outbox.
    let props = r#"<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:schedule-outbox-URL/><C:schedule-inbox-URL/></D:prop></D:propfind>"#;
    let (_, _, body) = e.dav(Some(&b), "PROPFIND", "/dav/principals/bob@example.com/", &[("depth", "0")], props).await;
    assert!(body.contains("<C:schedule-outbox-URL><D:href>/dav/calendars/bob@example.com/outbox/</D:href>"), "{body}");
    assert!(body.contains("<C:schedule-inbox-URL><D:href>/dav/calendars/bob@example.com/inbox/</D:href>"), "{body}");
    let outbox = "/dav/calendars/bob@example.com/outbox/";
    let (status, _, body) = e.dav(Some(&b), "PROPFIND", outbox, &[("depth", "0")], "").await;
    assert!(status == StatusCode::MULTI_STATUS && body.contains("<C:schedule-outbox/>") && body.contains("<C:schedule-send/>"), "{body}");
    let (status, _, body) = e.dav(Some(&b), "PROPFIND", "/dav/calendars/bob@example.com/inbox/", &[("depth", "1")], "").await;
    assert!(status == StatusCode::MULTI_STATUS && body.contains("<C:schedule-inbox/>"), "{body}");
    assert_eq!(hrefs(&body).0.len(), 1, "the inbox is empty: {body}");

    // Nothing shared yet: alice is as unknown as an outside address.
    let ask = fb_request(BOB, &[ALICE, "someone@example.org", BOB]);
    let (status, h, body) = e.dav(Some(&b), "POST", outbox, &[("content-type", "text/calendar")], &ask).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(h["content-type"].to_str().unwrap().contains("xml"));
    let got = schedule_answers(&body);
    assert_eq!(got.iter().map(|(a, s, _)| (a.as_str(), &s[..3])).collect::<Vec<_>>(), [
        ("mailto:alice@example.com", "3.7"),
        ("mailto:someone@example.org", "3.7"),
        ("mailto:bob@example.com", "2.0"),
    ]);
    assert!(got[2].2.is_empty(), "bob has no events");

    // Shared free/busy only: her busy time, as a REPLY, nothing else.
    let share = e.share(fam, BOB, "freebusy").await;
    let (_, _, body) = e.dav(Some(&b), "POST", outbox, &[], &ask).await;
    let got = schedule_answers(&body);
    assert_eq!((got[0].1.as_str(), got[0].2.clone()), ("2.0;Success", JANUARY_BUSY.map(str::to_string).to_vec()));
    assert!(body.contains("METHOD:REPLY") && body.contains("UID:fbreq-1") && body.contains("ATTENDEE:mailto:alice@example.com"), "{body}");
    assert_times_only(&body);
    // Alice asks about herself: her own calendars.
    let (_, _, body) = e.dav(Some(&a), "POST", "/dav/calendars/alice@example.com/outbox/", &[], &fb_request(ALICE, &[ALICE])).await;
    assert_eq!(schedule_answers(&body)[0].2, JANUARY_BUSY.map(str::to_string).to_vec());

    // Only as oneself, only VFREEBUSY.
    let (status, _, body) = e.dav(Some(&b), "POST", outbox, &[], &fb_request(ALICE, &[ALICE])).await;
    assert!(status == StatusCode::FORBIDDEN && body.contains("organizer-allowed"), "{body}");
    let (status, _, _) = e.dav(Some(&b), "POST", outbox, &[], &with_guest("x@x", "20270301T090000Z", "Invite").replace("VERSION:2.0", "VERSION:2.0\r\nMETHOD:REQUEST")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(e.dav(Some(&b), "POST", "/dav/calendars/bob@example.com/inbox/", &[], &ask).await.0, StatusCode::METHOD_NOT_ALLOWED);

    // Removed: unknown again at once.
    e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{fam}/members/{share}"), None).await;
    let (_, _, body) = e.dav(Some(&b), "POST", outbox, &[], &ask).await;
    assert!(schedule_answers(&body)[0].1.starts_with("3.7"), "{body}");
}
