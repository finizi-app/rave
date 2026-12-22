//! Free/busy sharing (#20) through the router: alice shares a calendar
//! "Free/busy only" with bob. Every way bob could read it gives times
//! only (the listing as busy blocks), or nothing: single events, details,
//! search, reminders, agents, CalDAV (`routes::tests::caldav`). Writes are
//! refused. Role changes count at the next request.

use super::*;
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
}

async fn env() -> Env {
    let t = TestEnv::builder(ALICE).build();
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
    Env { _t: t, app, services, alice, bob }
}

impl Env {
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

    async fn event(&self, extra: Value) -> String {
        let mut body = json!({ "start_time": "2027-03-01T09:00:00", "end_time": "2027-03-01T10:00:00" });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (status, v) = self.call(&self.alice, "POST", "/api/calendar/events", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v["id"].as_str().unwrap().to_string()
    }

    /// Alice's "Family" (green) with a meeting full of details, a tentative
    /// hour, a cancelled one and a daily series; the meeting's id.
    async fn family(&self) -> (i64, String) {
        let (status, v) = self.call(&self.alice, "POST", "/api/calendar/calendars", Some(json!({ "name": "Family", "color": "green" }))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        let cal = v["id"].as_i64().unwrap();
        let meeting = self
            .event(json!({
                "title": "Therapy", "description": "Private notes", "location": "Clinic street 1",
                "attendees": "[\"carol@example.com\"]", "meeting_url": "https://meet.example.com/x",
                "calendar": cal, "reminder_minutes": 10, "color": "purple"
            }))
            .await;
        self.event(json!({ "title": "Maybe lunch", "start_time": "2027-03-01T11:00:00", "end_time": "2027-03-01T12:00:00", "status": "tentative", "calendar": cal })).await;
        self.event(json!({ "title": "Called off", "start_time": "2027-03-01T13:00:00", "end_time": "2027-03-01T14:00:00", "status": "cancelled", "calendar": cal })).await;
        self.event(json!({ "title": "Daily walk", "start_time": "2027-03-01T18:00:00", "end_time": "2027-03-01T18:30:00", "recurrence_rule": "FREQ=DAILY;COUNT=5", "calendar": cal })).await;
        // Never shared: her default calendar.
        self.event(json!({ "title": "Doctor", "start_time": "2027-03-01T15:00:00", "end_time": "2027-03-01T16:00:00" })).await;
        (cal, meeting)
    }

    async fn share(&self, cal: i64, role: &str) -> String {
        let (status, v) = self.call(&self.alice, "POST", &format!("/api/calendar/calendars/{cal}/members"), Some(json!({ "login": BOB, "role": role }))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v["share"].as_str().unwrap().to_string()
    }

    async fn set_role(&self, cal: i64, share: &str, role: &str) {
        let (status, v) = self.call(&self.alice, "PUT", &format!("/api/calendar/calendars/{cal}/members/{share}"), Some(json!({ "role": role }))).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }

    /// Bob's events of 1–2 March 2027 from the calendar shared with him.
    async fn bobs(&self, share: &str) -> Vec<Value> {
        let (status, v) = self.call(&self.bob, "GET", "/api/calendar/events?start=2027-03-01T00:00:00&end=2027-03-02T23:59:59", None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["events"].as_array().unwrap().iter().filter(|e| e["id"].as_str().unwrap().starts_with(&format!("share:{share}:"))).cloned().collect()
    }
}

/// What a free/busy member must never get, anywhere in an answer.
fn assert_no_details(v: &Value, meeting: &str) {
    let text = v.to_string();
    for leak in ["Therapy", "Private notes", "Clinic", "carol@example.com", "meet.example.com", "Maybe lunch", "Daily walk", "Doctor", "Family", "green", "purple", "@rave", "FREQ=", meeting] {
        assert!(!text.contains(leak), "{leak} leaked: {text}");
    }
}

/// The blocks of 1–2 March (the listing may give a day more either side).
fn blocks(events: &[Value]) -> Vec<(String, String, String, bool)> {
    let mut v: Vec<_> = events
        .iter()
        .filter(|e| e["start_time"].as_str().unwrap() < "2027-03-03")
        .map(|e| (e["start_time"].as_str().unwrap().to_string(), e["end_time"].as_str().unwrap().to_string(), e["status"].as_str().unwrap().to_string(), e["all_day"].as_bool().unwrap()))
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn a_free_busy_member_sees_busy_blocks_and_nothing_else() {
    let e = env().await;
    let (cal, meeting) = e.family().await;
    let sid = e.share(cal, "freebusy").await;

    // The calendar in his list: the owner, no name, not the owner's colour.
    let (_, v) = e.call(&e.bob, "GET", "/api/calendar/calendars", None).await;
    let mine = v["shared_with_me"].as_array().unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!((mine[0]["role"].as_str(), mine[0]["name"].as_str(), mine[0]["color"].as_str()), (Some("freebusy"), Some(""), Some("blue")));
    assert_eq!(mine[0]["owner_login"].as_str(), Some(ALICE));
    assert_no_details(&v, &meeting);

    // The listing: busy blocks with times only (the test server's zone is UTC).
    let events = e.bobs(&sid).await;
    assert_eq!(blocks(&events), [
        ("2027-03-01T09:00:00Z".to_string(), "2027-03-01T10:00:00Z".to_string(), "confirmed".to_string(), false),
        ("2027-03-01T11:00:00Z".to_string(), "2027-03-01T12:00:00Z".to_string(), "tentative".to_string(), false),
        ("2027-03-01T18:00:00Z".to_string(), "2027-03-01T18:30:00Z".to_string(), "confirmed".to_string(), false),
        ("2027-03-02T18:00:00Z".to_string(), "2027-03-02T18:30:00Z".to_string(), "confirmed".to_string(), false),
    ]);
    for ev in &events {
        assert_eq!((ev["title"].as_str(), ev["description"].as_str(), ev["location"].as_str()), (Some(""), Some(""), Some("")));
        assert_eq!((ev["source"].as_str(), ev["attendees"].as_str(), ev["organizer"].as_str()), (Some("shared-freebusy"), Some("[]"), Some("")));
        assert!(ev["meeting_url"].is_null() && ev["source_uid"].is_null() && ev["recurrence_rule"].is_null() && ev["color"].is_null() && ev["reminder_minutes"].is_null());
        assert!(ev.get("series_id").is_none() && ev.get("calendar_id").is_none() && ev.get("guests").is_none() && ev.get("updated_by").is_none());
        assert_eq!((ev["shared"]["role"].as_str(), ev["shared"]["can_edit"].as_bool()), (Some("freebusy"), Some(false)));
        assert!(ev["id"].as_str().unwrap().starts_with(&format!("share:{sid}:busy-")));
    }
    assert_no_details(&json!(events), &meeting);

    // One event: none of them, busy block or the owner's id through the share.
    let real = format!("share:{sid}:{meeting}");
    let busy = events[0]["id"].as_str().unwrap().to_string();
    for id in [&busy, &real] {
        for uri in [format!("/api/calendar/events/{id}"), format!("/api/calendar/events/{id}/details")] {
            let (status, v) = e.call(&e.bob, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {v}");
            // (The answer may repeat the id he asked for, nothing more.)
            assert_no_details(&v, "Therapy");
        }
        // No writes.
        let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "title": "Mine" }))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        let (status, _) = e.call(&e.bob, "DELETE", &format!("/api/calendar/events/{id}"), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let new = json!({ "title": "Mine", "start_time": "2027-03-01T15:00:00", "end_time": "2027-03-01T16:00:00", "shared": sid });
    let (status, _) = e.call(&e.bob, "POST", "/api/calendar/events", Some(new)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, own) = e.call(&e.alice, "GET", &format!("/api/calendar/events/{meeting}"), None).await;
    assert_eq!((status, own["title"].as_str()), (StatusCode::OK, Some("Therapy")), "alice's event is as it was");

    // Search: not searched at all.
    for q in ["therapy", "clinic", "walk"] {
        let (status, v) = e.call(&e.bob, "GET", &format!("/api/search/all?q={q}"), None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let group = v["groups"].as_array().unwrap().iter().find(|g| g["kind"] == "calendar");
        assert!(group.is_none_or(|g| g["items"].as_array().unwrap().is_empty()), "{q}: {v}");
        assert_no_details(&v, &meeting);
    }

    // Reminders: none, whatever he chooses.
    let sharing = crate::calendar::sharing::Env::of(&e.services);
    assert!(crate::calendar::sharing::due_reminders(&sharing, &e.bob.1, 0, i64::MAX / 4).await.is_empty());
    e.call(&e.bob, "PUT", &format!("/api/calendar/shared/{sid}"), Some(json!({ "reminder": 60 }))).await;
    assert!(crate::calendar::sharing::due_reminders(&sharing, &e.bob.1, 0, i64::MAX / 4).await.is_empty());

    // Agents: nothing, not even busy times.
    let bob = e.bob.1.clone();
    let from = chrono::DateTime::parse_from_rfc3339("2027-03-01T00:00:00Z").unwrap().with_timezone(&chrono::Utc);
    let to = chrono::DateTime::parse_from_rfc3339("2027-03-03T00:00:00Z").unwrap().with_timezone(&chrono::Utc);
    let (listed, busy_of) = crate::db::pool::as_agent(async {
        (
            crate::calendar::sharing::list_events(&sharing, &bob, "2027-03-01T00:00:00", "2027-03-02T00:00:00").await.unwrap(),
            crate::calendar::sharing::busy_of_owner(&sharing, &bob, ALICE, from, to).await.unwrap(),
        )
    })
    .await;
    assert!(listed.is_empty() && busy_of.is_none());

    // His export names the membership only (owner, calendar, role).
    let memberships = crate::db::server::with_server_db(&e.services.server_db, move |c| crate::calendar::sharing::memberships(c, &bob)).await.unwrap();
    assert_eq!(memberships.len(), 1);
    assert_eq!((memberships[0].owner.as_str(), memberships[0].role), (ALICE, crate::calendar::sharing::Role::Freebusy));
    assert_no_details(&serde_json::to_value(&memberships).unwrap(), &meeting);
}

#[tokio::test]
async fn role_changes_count_at_the_next_request() {
    let e = env().await;
    let (cal, meeting) = e.family().await;
    let sid = e.share(cal, "read").await;
    let real = format!("share:{sid}:{meeting}");
    let titles = |v: &[Value]| v.iter().map(|e| e["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();

    assert!(titles(&e.bobs(&sid).await).contains(&"Therapy".to_string()));
    assert_eq!(e.call(&e.bob, "GET", &format!("/api/calendar/events/{real}"), None).await.0, StatusCode::OK);

    e.set_role(cal, &sid, "freebusy").await;
    let events = e.bobs(&sid).await;
    assert!(titles(&events).iter().all(String::is_empty), "{events:?}");
    assert_no_details(&json!(events), &meeting);
    assert_eq!(e.call(&e.bob, "GET", &format!("/api/calendar/events/{real}"), None).await.0, StatusCode::NOT_FOUND);
    let (_, v) = e.call(&e.bob, "GET", "/api/search/all?q=therapy", None).await;
    assert_no_details(&v, &meeting);

    e.set_role(cal, &sid, "write").await;
    assert!(titles(&e.bobs(&sid).await).contains(&"Therapy".to_string()));
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{real}"), Some(json!({ "title": "Therapy (moved)" }))).await;
    assert_eq!(status, StatusCode::OK);

    e.set_role(cal, &sid, "freebusy").await;
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{real}"), Some(json!({ "title": "Mine" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, v) = e.call(&e.alice, "GET", "/api/calendar/calendars", None).await;
    assert!(v["own"].as_array().unwrap().iter().any(|c| c["members"] == 1));
    let (_, v) = e.call(&e.alice, "GET", &format!("/api/calendar/calendars/{cal}/members"), None).await;
    assert_eq!(v["members"][0]["role"].as_str(), Some("freebusy"));
    let (_, v) = e.call(&e.alice, "GET", &format!("/api/calendar/calendars/{cal}/log"), None).await;
    assert!(v["log"][0]["detail"].as_str().unwrap().contains("to=freebusy"), "{v}");
}
