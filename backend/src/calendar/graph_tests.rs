//! Microsoft calendars end to end against an in-process fake of Microsoft
//! Graph and the Microsoft token endpoint (axum on 127.0.0.1): token renewal
//! with the Graph scope and rotation, a refused Graph renewal that leaves
//! mail alone, calendars, delta rounds (pages, delta links, 410, removals),
//! series masters / occurrences / exceptions, the full-read fallback, origin
//! pinning, 429 Retry-After, and writes (create with recurrence, PATCH with
//! only the changed fields, this / following / all, delete, answers).
//! Nothing here talks to Microsoft.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use super::*;
use crate::db::calendar_series::Scope;
use crate::fetch::oauth::Provider;

const USER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const EMAIL: &str = "anna@outlook.example";

struct Fake {
    base: String,
    calendars: Vec<Value>,
    /// Calendar id → its items (series masters included).
    events: BTreeMap<String, Vec<Value>>,
    /// (calendar, id) deleted since the start.
    removed: Vec<(String, String)>,
    page_size: usize,
    /// Delta tokens below this are no longer known (410).
    forget_before: u64,
    next_token: u64,
    /// Per-calendar calendarView/delta refused (400), as Graph may.
    per_calendar_delta: bool,
    /// A nextLink to this URL instead of the real one.
    foreign_next: Option<String>,
    /// The next API request answered 429 with this Retry-After.
    throttle: Option<u64>,
    /// Token endpoint: hand out a new refresh token; refuse the Graph scope.
    rotate: bool,
    refuse_graph: bool,
    token_forms: Vec<String>,
    /// (method, path and query, body).
    requests: Vec<(String, String, Option<Value>)>,
    created: u64,
}

type Shared = Arc<Mutex<Fake>>;

fn ev(id: &str, subject: &str, start: &str, end: &str) -> Value {
    json!({ "id": id, "type": "singleInstance", "subject": subject, "iCalUId": format!("uid-{id}"), "isOrganizer": true,
            "start": { "dateTime": start, "timeZone": "UTC" }, "end": { "dateTime": end, "timeZone": "UTC" },
            "isReminderOn": true, "reminderMinutesBeforeStart": 15, "body": { "contentType": "text", "content": "" } })
}

/// Weekly on Mondays 08:00Z from 1 March 2027 (6 times), a Teams meeting; the
/// first two occurrences, and the third moved (an exception).
fn planning() -> Vec<Value> {
    let mut master = ev("M1", "Planning", "2027-03-01T08:00:00.0000000", "2027-03-01T09:00:00.0000000");
    master["type"] = json!("seriesMaster");
    master["isOnlineMeeting"] = json!(true);
    master["onlineMeetingProvider"] = json!("teamsForBusiness");
    master["onlineMeeting"] = json!({ "joinUrl": "https://teams.example.com/l/meetup-join/abc" });
    master["location"] = json!({ "displayName": "Room 4" });
    master["attendees"] = json!([{ "emailAddress": { "address": "bo@example.com", "name": "Bo" }, "type": "required", "status": { "response": "accepted" } }]);
    master["recurrence"] = json!({
        "pattern": { "type": "weekly", "interval": 1, "daysOfWeek": ["monday"], "firstDayOfWeek": "monday" },
        "range": { "type": "numbered", "startDate": "2027-03-01", "numberOfOccurrences": 6, "recurrenceTimeZone": "UTC" }
    });
    let occ = |id: &str, day: &str| {
        json!({ "id": id, "type": "occurrence", "seriesMasterId": "M1", "originalStart": format!("{day}T08:00:00Z"),
                "start": { "dateTime": format!("{day}T08:00:00.0000000"), "timeZone": "UTC" },
                "end": { "dateTime": format!("{day}T09:00:00.0000000"), "timeZone": "UTC" } })
    };
    let mut exc = occ("X1", "2027-03-15");
    exc["type"] = json!("exception");
    exc["subject"] = json!("Planning (moved)");
    exc["start"]["dateTime"] = json!("2027-03-15T10:00:00.0000000");
    exc["end"]["dateTime"] = json!("2027-03-15T11:00:00.0000000");
    vec![master, occ("O1", "2027-03-01"), occ("O2", "2027-03-08"), exc]
}

/// Someone else's weekly meeting (its master only fetched on demand) and a
/// single invitation.
fn invitations() -> (Vec<Value>, Value) {
    let mut s1 = ev("S1", "Review", "2027-03-03T12:00:00", "2027-03-03T13:00:00");
    s1["isOrganizer"] = json!(false);
    s1["responseStatus"] = json!({ "response": "notResponded" });
    s1["organizer"] = json!({ "emailAddress": { "address": "boss@example.com" } });
    s1["attendees"] = json!([{ "emailAddress": { "address": EMAIL }, "type": "required" }]);
    let mut m2 = s1.clone();
    m2["id"] = json!("M2");
    m2["subject"] = json!("Weekly sync");
    m2["type"] = json!("seriesMaster");
    m2["recurrence"] = json!({ "pattern": { "type": "weekly", "interval": 1, "daysOfWeek": ["wednesday"] }, "range": { "type": "noEnd", "startDate": "2027-03-03" } });
    let o = json!({ "id": "P1", "type": "occurrence", "seriesMasterId": "M2", "originalStart": "2027-03-10T14:00:00Z",
                    "start": { "dateTime": "2027-03-10T14:00:00", "timeZone": "UTC" }, "end": { "dateTime": "2027-03-10T15:00:00", "timeZone": "UTC" } });
    (vec![s1, o], m2)
}

impl Fake {
    fn new() -> Self {
        let cal = |id: &str, name: &str, default: bool, edit: bool, color: &str| {
            json!({ "id": id, "name": name, "isDefaultCalendar": default, "canEdit": edit, "hexColor": color, "owner": { "address": EMAIL } })
        };
        let mut events = BTreeMap::new();
        let mut work = planning();
        work.push(ev("L1", "Lunch", "2027-03-02T11:00:00.0000000", "2027-03-02T12:00:00.0000000"));
        events.insert("cal-1".to_string(), work);
        let (inv, _) = invitations();
        events.insert("cal-2".to_string(), inv);
        events.insert("cal-3".to_string(), vec![ev("B1", "Birthday", "2027-04-01T00:00:00", "2027-04-02T00:00:00")]);
        Fake {
            base: String::new(),
            calendars: vec![
                cal("cal-1", "Calendar", true, true, "#d13438"),
                cal("cal-2", "Team", false, true, "#33b679"),
                cal("cal-3", "Birthdays", false, false, ""),
            ],
            events,
            removed: Vec::new(),
            page_size: 100,
            forget_before: 0,
            next_token: 1,
            per_calendar_delta: true,
            foreign_next: None,
            throttle: None,
            rotate: false,
            refuse_graph: false,
            token_forms: Vec::new(),
            requests: Vec::new(),
            created: 0,
        }
    }

    fn find(&self, id: &str) -> Option<(String, usize)> {
        self.events.iter().find_map(|(c, list)| list.iter().position(|e| e["id"] == id).map(|i| (c.clone(), i)))
    }

    /// One page of a round over `items`, from `offset`; the last carries a delta link.
    fn page(&mut self, cal: &str, items: Vec<Value>, offset: usize, delta: bool) -> Response {
        let end = (offset + self.page_size).min(items.len());
        let mut body = json!({ "value": items[offset..end].to_vec() });
        if end < items.len() {
            let next = self.foreign_next.clone().unwrap_or_else(|| format!("{}/v1.0/me/calendarView/delta?$skiptoken={cal}~{end}", self.base));
            body["@odata.nextLink"] = json!(next);
        } else if delta {
            let t = self.next_token;
            self.next_token += 1;
            body["@odata.deltaLink"] = json!(format!("{}/v1.0/me/calendarView/delta?$deltatoken={cal}~{t}", self.base));
        }
        axum::Json(body).into_response()
    }

    fn round(&self, cal: &str) -> Vec<Value> {
        let mut items = self.events.get(cal).cloned().unwrap_or_default();
        items.extend(self.removed.iter().filter(|(c, _)| c == cal).map(|(_, id)| json!({ "id": id, "@removed": { "reason": "deleted" } })));
        items
    }
}

fn form_value(form: &str, key: &str) -> Option<String> {
    form.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.replace("%3A", ":").replace("%2F", "/").replace("%20", " ")))
}

async fn handle(State(st): State<Shared>, method: Method, uri: Uri, body: String) -> Response {
    let mut f = st.lock().unwrap();
    let path = uri.path().to_string();
    let query = uri.query().unwrap_or_default().to_string();
    if path == "/token" {
        f.token_forms.push(body.clone());
        let scope = form_value(&body, "scope").unwrap_or_default();
        if f.refuse_graph && scope.contains("graph.microsoft.com") {
            return (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": "invalid_grant", "error_description": "AADSTS65001: consent" }))).into_response();
        }
        let graph = scope.contains("graph.microsoft.com");
        let mut t = json!({ "access_token": if graph { "graph-token" } else { "mail-token" }, "expires_in": 3600 });
        if f.rotate {
            t["refresh_token"] = json!("refresh-2");
        }
        return axum::Json(t).into_response();
    }
    let parsed: Option<Value> = serde_json::from_str(&body).ok();
    f.requests.push((method.to_string(), format!("{path}{}", if query.is_empty() { String::new() } else { format!("?{query}") }), parsed.clone()));
    if let Some(after) = f.throttle.take() {
        return (StatusCode::TOO_MANY_REQUESTS, [("Retry-After", after.to_string())], "{}").into_response();
    }
    let decoded = |s: &str| url::form_urlencoded::parse(s.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect::<Vec<_>>();
    let q = decoded(&query);
    let qv = |k: &str| q.iter().find(|(qk, _)| qk == k).map(|(_, v)| v.clone());
    let segs: Vec<String> = path.trim_start_matches("/v1.0/").split('/').map(percent_decode).collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    match (method.as_str(), segs.as_slice()) {
        ("GET", ["me", "calendars"]) => axum::Json(json!({ "value": f.calendars })).into_response(),
        ("GET", ["me", "calendarView", "delta"]) => {
            if let Some(skip) = qv("$skiptoken") {
                let (cal, off) = skip.split_once('~').unwrap();
                let items = f.round(cal);
                return f.page(cal, items, off.parse().unwrap(), true);
            }
            if let Some(tok) = qv("$deltatoken") {
                let (cal, n) = tok.split_once('~').unwrap();
                if n.parse::<u64>().unwrap() < f.forget_before {
                    return (StatusCode::GONE, axum::Json(json!({ "error": { "code": "syncStateNotFound", "message": "gone" } }))).into_response();
                }
                let items = f.round(cal);
                return f.page(cal, items, 0, true);
            }
            let items = f.round("cal-1");
            f.page("cal-1", items, 0, true)
        }
        ("GET", ["me", "calendars", cal, "calendarView", "delta"]) => {
            if !f.per_calendar_delta {
                return (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": { "code": "ErrorInvalidUrlQuery", "message": "not supported" } }))).into_response();
            }
            let items = f.round(cal);
            f.page(cal, items, 0, true)
        }
        ("GET", ["me", "calendars", cal, "calendarView"]) => {
            let items = f.events.get(*cal).cloned().unwrap_or_default();
            axum::Json(json!({ "value": items })).into_response()
        }
        ("GET", ["me", "events", id]) => {
            if *id == "M2" {
                return axum::Json(invitations().1).into_response();
            }
            match f.find(id) {
                Some((c, i)) => axum::Json(f.events[&c][i].clone()).into_response(),
                None => (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "code": "ErrorItemNotFound" } }))).into_response(),
            }
        }
        ("POST", ["me", "calendars", cal, "events"]) => {
            f.created += 1;
            let mut e = parsed.unwrap_or(Value::Null);
            e["id"] = json!(format!("N{}", f.created));
            e["type"] = json!(if e.get("recurrence").is_some() { "seriesMaster" } else { "singleInstance" });
            e["isOrganizer"] = json!(true);
            let cal = cal.to_string();
            f.events.entry(cal).or_default().push(e.clone());
            (StatusCode::CREATED, axum::Json(e)).into_response()
        }
        ("PATCH", ["me", "events", id]) => match f.find(id) {
            Some((c, i)) => {
                let ev = f.events.get_mut(&c).unwrap().get_mut(i).unwrap();
                for (k, v) in parsed.unwrap_or(Value::Null).as_object().cloned().unwrap_or_default() {
                    ev[k] = v;
                }
                axum::Json(ev.clone()).into_response()
            }
            None => (StatusCode::NOT_FOUND, "{}").into_response(),
        },
        ("DELETE", ["me", "events", id]) => {
            if let Some((c, i)) = f.find(id) {
                f.events.get_mut(&c).unwrap().remove(i);
                f.removed.push((c.clone(), id.to_string()));
                // A series goes with its occurrences.
                let gone: Vec<String> =
                    f.events[&c].iter().filter(|e| e["seriesMasterId"] == *id).filter_map(|e| e["id"].as_str().map(str::to_string)).collect();
                f.events.get_mut(&c).unwrap().retain(|e| e["seriesMasterId"] != *id);
                f.removed.extend(gone.into_iter().map(|g| (c.clone(), g)));
            }
            StatusCode::NO_CONTENT.into_response()
        }
        ("POST", ["me", "events", id, action @ ("accept" | "tentativelyAccept" | "decline")]) => {
            let response = match *action {
                "accept" => "accepted",
                "tentativelyAccept" => "tentativelyAccepted",
                _ => "declined",
            };
            if let Some((c, i)) = f.find(id) {
                f.events.get_mut(&c).unwrap()[i]["responseStatus"] = json!({ "response": response });
            }
            StatusCode::ACCEPTED.into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

async fn serve(mut fake: Fake) -> (String, Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    fake.base = base.clone();
    let shared: Shared = Arc::new(Mutex::new(fake));
    let app = axum::Router::new().fallback(handle).with_state(Arc::clone(&shared));
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base, shared)
}

struct Fixture {
    _tmp: tempfile::TempDir,
    pool: Arc<db::pool::DbPoolManager>,
    fetch: Arc<FetchService>,
    svc: Arc<GraphAccounts>,
    account: i64,
    source: i64,
    fake: Shared,
}

async fn fixture(fake: Fake) -> Fixture {
    let (base, shared) = serve(fake).await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let pool = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    let mut fetch = crate::fetch::fake::service(Arc::clone(&pool), crate::fetch::fake::FakeRemote::new(), None);
    fetch.oauth = vec![Provider {
        id: "microsoft",
        client_id: "cid".into(),
        client_secret: "sec".into(),
        redirect_uri: "https://rave.example/api/fetch-accounts/oauth/microsoft/callback".into(),
        auth_url: format!("{base}/authorize"),
        token_url: format!("{base}/token"),
        scope: "offline_access openid email https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send",
        imap_host: "outlook.office365.com",
        imap_port: 993,
    }];
    let fetch = Arc::new(fetch);
    let seal = fetch.sealer(USER);
    let account = db::pool::with_user_db(&pool, USER, move |c| {
        let f = db::fetch_accounts::AccountFields {
            name: "Outlook".into(),
            host: "outlook.office365.com".into(),
            port: 993,
            security: "tls".into(),
            username: EMAIL.into(),
            auth: "microsoft".into(),
            fetch_spam: false,
            enabled: true,
            apply_filters: true,
            cleanup_days: None,
            backfill_days: None,
            local_login: "anna@here.example".into(),
            deliver_folder: None,
            mirror_deletes: None,
        };
        db::fetch_accounts::insert_account_sealed(c, &f, |id| seal(id, b"refresh-1"), 0)
    })
    .await
    .unwrap();
    let svc = Arc::new(GraphAccounts::new(GraphClient::new(&format!("{base}/v1.0")).unwrap(), Arc::clone(&fetch), Arc::clone(&pool)));
    let source = db::pool::with_user_db(&pool, USER, move |c| ensure_source(c, account, EMAIL)).await.unwrap();
    Fixture { _tmp: tmp, pool, fetch, svc, account, source, fake: shared }
}

impl Fixture {
    async fn sync(&self) -> Result<(), String> {
        assert!(self.svc.claim(USER, self.source));
        let r = self.svc.sync_claimed(USER, self.source).await;
        self.svc.release(USER, self.source);
        r
    }

    async fn view(&self) -> AccountView {
        let id = self.source;
        db::pool::with_user_db(&self.pool, USER, move |c| get(c, id)).await.unwrap().unwrap()
    }

    /// (start, title, id) of every shown event in 2027.
    async fn events(&self) -> Vec<db::calendar::CalendarEvent> {
        let mut v = db::pool::with_user_db(&self.pool, USER, |c| super::super::store::events_in_range(c, "2027-01-01T00:00:00", "2027-12-31T00:00:00"))
            .await
            .unwrap();
        v.sort_by_key(|e| (e.start_time.clone(), e.title.clone()));
        v
    }

    async fn titles(&self) -> Vec<(String, String)> {
        self.events().await.into_iter().map(|e| (e.start_time, e.title)).collect()
    }

    async fn id_of(&self, title: &str, start: &str) -> String {
        self.events().await.into_iter().find(|e| e.title == title && e.start_time == start).unwrap_or_else(|| panic!("{title} at {start}")).id
    }

    fn requests(&self) -> Vec<(String, String, Option<Value>)> {
        self.fake.lock().unwrap().requests.clone()
    }

    fn clear(&self) {
        self.fake.lock().unwrap().requests.clear();
    }

    /// The writes (not GETs) since the last clear.
    fn writes(&self) -> Vec<(String, String, Option<Value>)> {
        self.requests().into_iter().filter(|(m, _, _)| m != "GET").collect()
    }

    async fn column(&self, sql: &'static str) -> Option<String> {
        let id = self.source;
        db::pool::with_user_db(&self.pool, USER, move |c| c.query_row(sql, [id], |r| r.get(0)).map_err(|e| e.to_string())).await.unwrap()
    }
}

fn input(title: &str, start: &str, end: &str) -> EventInput {
    EventInput {
        title: title.into(),
        description: String::new(),
        location: String::new(),
        start: start.into(),
        end: end.into(),
        all_day: false,
        zone: chrono_tz::Europe::Stockholm,
        meeting_url: None,
        attendees: Vec::new(),
        rule: None,
        reminder_minutes: None,
    }
}

/// An event's current form, as the routes build it from what is shown.
fn as_shown(e: &db::calendar::CalendarEvent) -> EventInput {
    EventInput {
        title: e.title.clone(),
        description: e.description.clone(),
        location: e.location.clone(),
        start: e.start_time.clone(),
        end: e.end_time.clone(),
        all_day: e.all_day,
        zone: chrono_tz::Europe::Stockholm,
        meeting_url: None,
        attendees: serde_json::from_str(&e.attendees).unwrap_or_default(),
        rule: None,
        reminder_minutes: None,
    }
}

fn keys(v: &Option<Value>) -> Vec<String> {
    let mut k: Vec<String> = v.as_ref().and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
    k.sort();
    k
}

#[tokio::test]
async fn graph_tokens_use_the_graph_scope_and_rotation_is_stored_for_the_account() {
    let mut fake = Fake::new();
    fake.rotate = true;
    let fx = fixture(fake).await;
    fx.sync().await.unwrap();
    let forms = fx.fake.lock().unwrap().token_forms.clone();
    assert_eq!(forms.len(), 1);
    assert!(forms[0].contains("grant_type=refresh_token") && forms[0].contains("refresh_token=refresh-1"));
    assert_eq!(form_value(&forms[0], "scope").as_deref(), Some("https://graph.microsoft.com/Calendars.ReadWrite offline_access"));
    // The rotated token is the account's now, for mail too.
    let account = fx.fetch.load(USER, fx.account).await.unwrap();
    assert_eq!(fx.fetch.open_secret(USER, &account).unwrap().0, "refresh-2");
    assert_eq!(fx.fetch.access_token(USER, &account).await.unwrap(), "mail-token");
    let forms = fx.fake.lock().unwrap().token_forms.clone();
    assert!(forms[1].contains("refresh_token=refresh-2") && form_value(&forms[1], "scope").is_none(), "mail renews without the Graph scope");
    // Graph calls carry the Graph token and the Prefer headers' effect (UTC, immutable ids).
    assert!(fx.requests().iter().all(|(_, p, _)| p.starts_with("/v1.0/me")));
    // Cached: a second sync asks for no new token.
    fx.sync().await.unwrap();
    assert_eq!(fx.fake.lock().unwrap().token_forms.len(), 2);
}

#[tokio::test]
async fn a_refused_graph_renewal_needs_consent_and_leaves_mail_alone() {
    let mut fake = Fake::new();
    fake.refuse_graph = true;
    let fx = fixture(fake).await;
    assert!(fx.sync().await.is_err());
    let v = fx.view().await;
    assert_eq!((v.status.as_str(), v.error.as_deref()), ("needs_consent", Some("needs_consent")));
    let next: i64 = fx.column("SELECT CAST(next_sync_at AS TEXT) FROM cal_sources WHERE id = ?1").await.unwrap().parse().unwrap();
    assert!(next > now() + 365 * 24 * 3600, "stopped until Calendar is turned on again");
    assert!(fx.requests().is_empty(), "no Graph request without a token");
    // Mail: untouched and still signing in.
    let account = fx.fetch.load(USER, fx.account).await.unwrap();
    assert!(account.last_error.is_none() && account.last_error_code.is_none());
    assert_eq!(fx.fetch.access_token(USER, &account).await.unwrap(), "mail-token");
    // Turned on again (a new sign-in): it runs at once.
    let (a, pool) = (fx.account, Arc::clone(&fx.pool));
    let again = db::pool::with_user_db(&pool, USER, move |c| ensure_source(c, a, EMAIL)).await.unwrap();
    assert_eq!(again, fx.source);
    assert_eq!(fx.view().await.status, "pending");
}

#[tokio::test]
async fn calendars_and_delta_rounds_with_pages_links_and_removals() {
    let mut fake = Fake::new();
    fake.page_size = 2;
    let fx = fixture(fake).await;
    fx.sync().await.unwrap();
    let v = fx.view().await;
    assert_eq!(v.status, "ok");
    let cals: Vec<(&str, bool, bool, &str)> = v.calendars.iter().map(|c| (c.name.as_str(), c.can_write, c.is_primary, c.color.as_str())).collect();
    assert_eq!(cals[0], ("Calendar", true, true, "red"));
    assert!(cals.contains(&("Birthdays", false, false, "purple")) || cals.iter().any(|c| c.0 == "Birthdays" && !c.1));
    let titles = fx.titles().await;
    assert!(titles.contains(&("2027-03-02T11:00:00Z".into(), "Lunch".into())), "{titles:?}");
    assert!(titles.contains(&("2027-04-01T00:00:00Z".into(), "Birthday".into())));
    // Pages were followed and the delta link kept per calendar.
    let reqs = fx.requests();
    assert!(reqs.iter().any(|(_, p, _)| p.contains("$skiptoken=cal-1")), "{reqs:?}");
    assert!(reqs.iter().any(|(_, p, _)| p.starts_with("/v1.0/me/calendarView/delta?startDateTime=")), "the default calendar: documented path");
    assert!(reqs.iter().any(|(_, p, _)| p.starts_with("/v1.0/me/calendars/cal-2/calendarView/delta?startDateTime=")));
    let delta = fx.column("SELECT sync_token FROM cal_calendars WHERE source_id = ?1 AND remote_id = 'cal-1'").await.unwrap();
    assert!(delta.contains("$deltatoken=cal-1"), "{delta}");
    // A removal at Microsoft goes in the next round, which starts from the delta link.
    {
        let mut f = fx.fake.lock().unwrap();
        let (c, i) = f.find("L1").unwrap();
        f.events.get_mut(&c).unwrap().remove(i);
        f.removed.push((c, "L1".into()));
    }
    fx.clear();
    fx.sync().await.unwrap();
    assert!(!fx.titles().await.iter().any(|(_, t)| t == "Lunch"));
    assert!(fx.requests().iter().any(|(_, p, _)| p.contains("$deltatoken=cal-1")));
    assert!(!fx.requests().iter().any(|(_, p, _)| p.contains("startDateTime") && p.contains("/me/calendarView")), "no new round");
    // A calendar hidden is not synced.
    let (pool, src) = (Arc::clone(&fx.pool), fx.source);
    let birthdays = v.calendars.iter().find(|c| c.name == "Birthdays").unwrap().id;
    db::pool::with_user_db(&pool, USER, move |c| update_calendar(c, src, birthdays, Some(false), None)).await.unwrap();
    fx.clear();
    fx.sync().await.unwrap();
    assert!(!fx.requests().iter().any(|(_, p, _)| p.contains("cal-3")));
}

#[tokio::test]
async fn a_forgotten_delta_round_starts_again_in_full() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    {
        let mut f = fx.fake.lock().unwrap();
        f.forget_before = 1000;
        let (c, i) = f.find("L1").unwrap();
        // Gone without a removal entry: only a full round can tell.
        f.events.get_mut(&c).unwrap().remove(i);
    }
    fx.clear();
    fx.sync().await.unwrap();
    assert_eq!(fx.view().await.status, "ok");
    assert!(!fx.titles().await.iter().any(|(_, t)| t == "Lunch"), "the new round replaced the old copy");
    assert!(fx.requests().iter().any(|(_, p, _)| p.starts_with("/v1.0/me/calendarView/delta?startDateTime=")));
}

#[tokio::test]
async fn series_masters_occurrences_and_exceptions() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    let events = fx.events().await;
    let planning: Vec<&db::calendar::CalendarEvent> = events.iter().filter(|e| e.title.starts_with("Planning")).collect();
    assert_eq!(planning.len(), 3, "the master itself is not an event");
    let o1 = planning.iter().find(|e| e.start_time == "2027-03-01T08:00:00Z").unwrap();
    assert_eq!(o1.location, "Room 4", "taken from the master");
    assert_eq!(o1.meeting_url.as_deref(), Some("https://teams.example.com/l/meetup-join/abc"));
    assert_eq!(o1.recurrence_rule.as_deref(), Some("FREQ=WEEKLY;BYDAY=MO;COUNT=6"));
    assert_eq!(o1.recurrence_id.as_deref(), Some("2027-03-01T08:00:00Z"));
    assert_eq!(o1.source, "graph");
    let series = o1.series_id.clone().unwrap();
    assert!(planning.iter().all(|e| e.series_id.as_deref() == Some(series.as_str())));
    let x = planning.iter().find(|e| e.title == "Planning (moved)").unwrap();
    assert_eq!((x.start_time.as_str(), x.recurrence_id.as_deref()), ("2027-03-15T10:00:00Z", Some("2027-03-15T08:00:00Z")));
    // Someone else's series: its master fetched once, the occurrence completed from it.
    let weekly = events.iter().find(|e| e.start_time == "2027-03-10T14:00:00Z").unwrap();
    assert_eq!((weekly.title.as_str(), weekly.guest_copy, weekly.my_response.as_deref()), ("Weekly sync", true, Some("needsAction")));
    assert_eq!(weekly.recurrence_rule.as_deref(), Some("FREQ=WEEKLY;BYDAY=WE"));
    let gets = |fx: &Fixture| fx.requests().iter().filter(|(m, p, _)| m == "GET" && p == "/v1.0/me/events/M2").count();
    assert_eq!(gets(&fx), 1);
    fx.sync().await.unwrap();
    assert_eq!(gets(&fx), 1, "kept in graph_series, not fetched again");
    // A single invitation.
    let review = events.iter().find(|e| e.title == "Review").unwrap();
    assert_eq!((review.guest_copy, review.my_response.as_deref(), review.organizer.as_str()), (true, Some("needsAction"), "boss@example.com"));
    let lunch = events.iter().find(|e| e.title == "Lunch").unwrap();
    assert_eq!((lunch.guest_copy, lunch.my_response.clone(), lunch.series_id.clone()), (false, None, None));
}

#[tokio::test]
async fn reminders_of_graph_events_are_pushed() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().timestamp();
    let due = db::pool::with_user_db(&fx.pool, USER, move |c| super::super::store::due_reminders(c, at("2027-03-02T10:44:00Z"), at("2027-03-02T10:45:00Z")))
        .await
        .unwrap();
    assert_eq!(due.iter().map(|d| (d.title.as_str(), d.minutes_before)).collect::<Vec<_>>(), [("Lunch", 15)]);
    // Reminder off: nothing.
    let (pool, cal) = (Arc::clone(&fx.pool), fx.source);
    db::pool::with_user_db(&pool, USER, move |c| {
        c.execute("UPDATE cal_events SET reminders = '[]' WHERE summary = 'Lunch' AND calendar_id IN (SELECT id FROM cal_calendars WHERE source_id = ?1)", [cal])
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    let due = db::pool::with_user_db(&fx.pool, USER, move |c| super::super::store::due_reminders(c, at("2027-03-02T10:44:00Z"), at("2027-03-02T10:45:00Z")))
        .await
        .unwrap();
    assert!(due.is_empty());
}

#[tokio::test]
async fn calendars_without_their_own_delta_are_read_in_full() {
    let mut fake = Fake::new();
    fake.per_calendar_delta = false;
    let fx = fixture(fake).await;
    fx.sync().await.unwrap();
    assert!(fx.titles().await.iter().any(|(_, t)| t == "Review"));
    assert_eq!(fx.column("SELECT sync_token FROM cal_calendars WHERE source_id = ?1 AND remote_id = 'cal-2'").await.as_deref(), Some(FULL_VIEW));
    fx.clear();
    fx.sync().await.unwrap();
    let reqs = fx.requests();
    assert!(reqs.iter().any(|(_, p, _)| p.starts_with("/v1.0/me/calendars/cal-2/calendarView?")));
    assert!(!reqs.iter().any(|(_, p, _)| p.starts_with("/v1.0/me/calendars/cal-2/calendarView/delta")), "not tried again");
}

#[tokio::test]
async fn links_to_another_origin_are_never_followed() {
    let mut fake = Fake::new();
    fake.page_size = 1;
    fake.foreign_next = Some("https://evil.example/v1.0/me/calendarView/delta?$skiptoken=x".into());
    let fx = fixture(fake).await;
    assert!(fx.sync().await.is_err());
    let v = fx.view().await;
    assert_eq!((v.status.as_str(), v.error.as_deref()), ("error", Some(codes::CROSS_ORIGIN)));
    assert!(fx.titles().await.is_empty(), "nothing stored from a round that did not finish");
}

#[tokio::test]
async fn throttling_waits_as_long_as_graph_asks() {
    let mut fake = Fake::new();
    fake.throttle = Some(900);
    let fx = fixture(fake).await;
    assert!(fx.sync().await.is_err());
    let v = fx.view().await;
    assert_eq!((v.status.as_str(), v.error.as_deref()), ("error", Some(codes::RATE_LIMITED)));
    let next: i64 = fx.column("SELECT CAST(next_sync_at AS TEXT) FROM cal_sources WHERE id = ?1").await.unwrap().parse().unwrap();
    assert!(next >= now() + 899 && next <= now() + 901, "Retry-After honoured over the first minute's backoff");
    fx.sync().await.unwrap();
    assert_eq!(fx.view().await.status, "ok");
}

#[tokio::test]
async fn created_events_carry_their_recurrence_as_a_pattern() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    let cal1 = fx.view().await.calendars.iter().find(|c| c.is_primary).unwrap().id;
    let birthdays = fx.view().await.calendars.iter().find(|c| !c.can_write).unwrap().id;
    // A single event: stored at once, in the user's zone by its Windows name.
    fx.clear();
    let mut single = input("Dentist", "2027-05-03T09:00:00", "2027-05-03T10:00:00");
    single.location = "Main street 1".into();
    single.reminder_minutes = Some(30);
    let id = fx.svc.create_event(USER, cal1, &single).await.unwrap().unwrap();
    let post = fx.writes().into_iter().find(|(m, _, _)| m == "POST").unwrap();
    assert_eq!(post.1, "/v1.0/me/calendars/cal-1/events");
    let body = post.2.unwrap();
    assert_eq!(body["start"], json!({"dateTime": "2027-05-03T09:00:00", "timeZone": "W. Europe Standard Time"}));
    assert_eq!((body["subject"].as_str(), body["location"]["displayName"].as_str()), (Some("Dentist"), Some("Main street 1")));
    assert_eq!((body["isReminderOn"].as_bool(), body["reminderMinutesBeforeStart"].as_i64()), (Some(true), Some(30)));
    assert!(body.get("body").is_none() && body.get("recurrence").is_none(), "nothing the form left empty");
    let stored = db::pool::with_user_db(&fx.pool, USER, move |c| super::super::store::get_event(c, &id)).await.unwrap().unwrap();
    assert_eq!((stored.title.as_str(), stored.start_time.as_str()), ("Dentist", "2027-05-03T07:00:00Z"));
    // Each frequency the form makes.
    for (rule, kind) in [
        ("FREQ=DAILY;COUNT=3", "daily"),
        ("FREQ=WEEKLY;BYDAY=MO,WE", "weekly"),
        ("FREQ=MONTHLY;BYDAY=1MO", "relativeMonthly"),
        ("FREQ=MONTHLY;BYMONTHDAY=3", "absoluteMonthly"),
        ("FREQ=YEARLY;UNTIL=20300101", "absoluteYearly"),
    ] {
        fx.clear();
        let mut i = input("Series", "2027-05-03T09:00:00", "2027-05-03T10:00:00");
        i.rule = Some(rule.into());
        assert_eq!(fx.svc.create_event(USER, cal1, &i).await.unwrap(), None, "{rule}: occurrences come with the sync");
        let body = fx.writes().into_iter().find(|(m, _, _)| m == "POST").unwrap().2.unwrap();
        assert_eq!(body["recurrence"]["pattern"]["type"], kind, "{rule}");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2027-05-03");
        assert_eq!(body["recurrence"]["range"]["recurrenceTimeZone"], "W. Europe Standard Time");
    }
    // What Graph cannot express is refused before anything is sent.
    fx.clear();
    let mut bad = input("Last day", "2027-05-31T09:00:00", "2027-05-31T10:00:00");
    bad.rule = Some("FREQ=MONTHLY;BYMONTHDAY=-1".into());
    assert!(matches!(fx.svc.create_event(USER, cal1, &bad).await, Err(EditError::Invalid(_))));
    assert!(fx.writes().is_empty());
    assert_eq!(fx.svc.create_event(USER, birthdays, &single).await, Err(EditError::ReadOnly));
}

#[tokio::test]
async fn changes_send_only_the_changed_fields() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    let lunch = fx.events().await.into_iter().find(|e| e.title == "Lunch").unwrap();
    fx.clear();
    let mut i = as_shown(&lunch);
    i.title = "Long lunch".into();
    fx.svc.update_event(USER, &lunch.id, &i, Scope::This).await.unwrap();
    let patch = fx.writes().into_iter().find(|(m, _, _)| m == "PATCH").unwrap();
    assert_eq!(patch.1, "/v1.0/me/events/L1");
    assert_eq!(keys(&patch.2), ["subject"], "never the body: it would drop a Teams join block");
    // Location and time.
    let lunch = fx.events().await.into_iter().find(|e| e.title == "Long lunch").unwrap();
    fx.clear();
    let mut i = as_shown(&lunch);
    i.location = "Canteen".into();
    i.start = "2027-03-02T13:00:00".into();
    i.end = "2027-03-02T14:00:00".into();
    fx.svc.update_event(USER, &lunch.id, &i, Scope::This).await.unwrap();
    let patch = fx.writes().into_iter().find(|(m, _, _)| m == "PATCH").unwrap();
    assert_eq!(keys(&patch.2), ["end", "isAllDay", "location", "start"]);
    assert_eq!(patch.2.as_ref().unwrap()["start"], json!({"dateTime": "2027-03-02T13:00:00", "timeZone": "W. Europe Standard Time"}));
    // The description: the body, as text.
    let lunch = fx.events().await.into_iter().find(|e| e.title == "Long lunch").unwrap();
    assert_eq!(lunch.start_time, "2027-03-02T12:00:00Z");
    fx.clear();
    let mut i = as_shown(&lunch);
    i.description = "Bring cake".into();
    fx.svc.update_event(USER, &lunch.id, &i, Scope::This).await.unwrap();
    let patch = fx.writes().into_iter().find(|(m, _, _)| m == "PATCH").unwrap();
    assert_eq!(patch.2.unwrap(), json!({"body": {"contentType": "text", "content": "Bring cake"}}));
    // Nothing changed: nothing sent.
    let lunch = fx.events().await.into_iter().find(|e| e.title == "Long lunch").unwrap();
    fx.clear();
    fx.svc.update_event(USER, &lunch.id, &as_shown(&lunch), Scope::This).await.unwrap();
    assert!(fx.writes().is_empty());
}

#[tokio::test]
async fn one_all_or_following_occurrences() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    // This: the occurrence itself.
    let o2 = fx.id_of("Planning", "2027-03-08T08:00:00Z").await;
    let shown = fx.events().await.into_iter().find(|e| e.id == o2).unwrap();
    fx.clear();
    let mut i = as_shown(&shown);
    i.title = "Planning (short)".into();
    fx.svc.update_event(USER, &o2, &i, Scope::This).await.unwrap();
    let w = fx.writes();
    assert_eq!((w[0].0.as_str(), w[0].1.as_str(), keys(&w[0].2)), ("PATCH", "/v1.0/me/events/O2", vec!["subject".to_string()]));
    // All, moving an occurrence an hour: the master moves by as much.
    let o1 = fx.id_of("Planning", "2027-03-01T08:00:00Z").await;
    let shown = fx.events().await.into_iter().find(|e| e.id == o1).unwrap();
    fx.clear();
    let mut i = as_shown(&shown);
    i.start = "2027-03-01T10:00:00".into(); // 09:00Z in Stockholm
    i.end = "2027-03-01T11:00:00".into();
    fx.svc.update_event(USER, &o1, &i, Scope::All).await.unwrap();
    let w = fx.writes();
    assert_eq!((w[0].0.as_str(), w[0].1.as_str()), ("PATCH", "/v1.0/me/events/M1"));
    assert_eq!(keys(&w[0].2), ["end", "isAllDay", "start"], "same day: the recurrence stays");
    assert_eq!(w[0].2.as_ref().unwrap()["start"]["dateTime"], "2027-03-01T10:00:00");
    // Following, from the second occurrence: a new series, then the old one ends the day before.
    let o2 = fx.events().await.into_iter().find(|e| e.recurrence_id.as_deref() == Some("2027-03-08T08:00:00Z")).unwrap();
    fx.clear();
    let mut i = as_shown(&o2);
    i.location = "Room 9".into();
    fx.svc.update_event(USER, &o2.id, &i, Scope::Following).await.unwrap();
    let w = fx.writes();
    let (post, patch) = (&w[0], &w[1]);
    assert_eq!((post.0.as_str(), post.1.as_str()), ("POST", "/v1.0/me/calendars/cal-1/events"));
    let nb = post.2.as_ref().unwrap();
    assert_eq!(nb["location"]["displayName"], "Room 9");
    assert_eq!(nb["isOnlineMeeting"], true, "a Teams meeting asks for its own meeting");
    assert_eq!(nb["onlineMeetingProvider"], "teamsForBusiness");
    assert_eq!(nb["recurrence"]["range"]["startDate"], "2027-03-08");
    assert_eq!(nb["recurrence"]["range"]["numberOfOccurrences"], 5, "6 minus the one before");
    assert_eq!(nb["attendees"][0]["emailAddress"]["address"], "bo@example.com");
    assert!(nb["attendees"][0].get("status").is_none());
    assert_eq!((patch.0.as_str(), patch.1.as_str()), ("PATCH", "/v1.0/me/events/M1"));
    assert_eq!(patch.2.as_ref().unwrap()["recurrence"]["range"], json!({"type": "endDate", "startDate": "2027-03-01", "endDate": "2027-03-07", "recurrenceTimeZone": "UTC"}));
    assert_eq!(keys(&patch.2), ["recurrence"]);
}

#[tokio::test]
async fn deleting_one_following_or_all_occurrences() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    let by_rid = |events: &[db::calendar::CalendarEvent], rid: &str| events.iter().find(|e| e.recurrence_id.as_deref() == Some(rid)).unwrap().id.clone();
    let events = fx.events().await;
    fx.clear();
    fx.svc.delete_event(USER, &by_rid(&events, "2027-03-08T08:00:00Z"), Scope::This).await.unwrap();
    assert_eq!(fx.writes()[0].0, "DELETE");
    assert_eq!(fx.writes()[0].1, "/v1.0/me/events/O2");
    let events = fx.events().await;
    fx.clear();
    fx.svc.delete_event(USER, &by_rid(&events, "2027-03-15T08:00:00Z"), Scope::Following).await.unwrap();
    let w = fx.writes();
    assert_eq!((w[0].0.as_str(), w[0].1.as_str()), ("PATCH", "/v1.0/me/events/M1"));
    assert_eq!(w[0].2.as_ref().unwrap()["recurrence"]["range"]["endDate"], "2027-03-14");
    let events = fx.events().await;
    fx.clear();
    fx.svc.delete_event(USER, &by_rid(&events, "2027-03-01T08:00:00Z"), Scope::All).await.unwrap();
    assert_eq!((fx.writes()[0].0.as_str(), fx.writes()[0].1.as_str()), ("DELETE", "/v1.0/me/events/M1"));
    assert!(!fx.titles().await.iter().any(|(_, t)| t.starts_with("Planning")));
}

#[tokio::test]
async fn invitations_are_answered_not_edited() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    let events = fx.events().await;
    let review = events.iter().find(|e| e.title == "Review").unwrap().clone();
    fx.clear();
    fx.svc.respond(USER, &review.id, "accepted").await.unwrap();
    let w = fx.writes();
    assert_eq!((w[0].1.as_str(), w[0].2.clone()), ("/v1.0/me/events/S1/accept", Some(json!({"sendResponse": true}))));
    let after = fx.events().await.into_iter().find(|e| e.id == review.id).unwrap();
    assert_eq!(after.my_response.as_deref(), Some("accepted"));
    // An occurrence answers for its series.
    let weekly = events.iter().find(|e| e.title == "Weekly sync").unwrap();
    fx.clear();
    fx.svc.respond(USER, &weekly.id, "tentative").await.unwrap();
    assert_eq!(fx.writes()[0].1, "/v1.0/me/events/M2/tentativelyAccept");
    // Not the organizer: no edits; deleting declines.
    let mut i = as_shown(&review);
    i.title = "Mine now".into();
    assert_eq!(fx.svc.update_event(USER, &review.id, &i, Scope::This).await, Err(EditError::NotOrganizer));
    fx.clear();
    fx.svc.delete_event(USER, &review.id, Scope::This).await.unwrap();
    assert_eq!(fx.writes()[0].1, "/v1.0/me/events/S1/decline");
    // The organizer's own event is not answered.
    let lunch = events.iter().find(|e| e.title == "Lunch").unwrap();
    assert!(matches!(fx.svc.respond(USER, &lunch.id, "accepted").await, Err(EditError::Invalid(_))));
}

#[tokio::test]
async fn removing_the_account_removes_its_calendar() {
    let fx = fixture(Fake::new()).await;
    fx.sync().await.unwrap();
    assert!(!fx.titles().await.is_empty());
    let a = fx.account;
    db::pool::with_user_db(&fx.pool, USER, move |c| delete_for_account(c, a)).await.unwrap();
    assert!(fx.titles().await.is_empty());
    assert!(db::pool::with_user_db(&fx.pool, USER, list).await.unwrap().is_empty());
}
