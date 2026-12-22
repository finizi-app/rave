//! Invitations Rave mails for its own calendars (`calendar::scheduling`)
//! through the router: what a save answers, the iTIP log behind the outbox,
//! "don't send this time" (saving and deleting), the guest limit, the organizer identity of a
//! calendar, and no mail at all in the demo.

use super::*;
use serde_json::{Value, json};

const USER: &str = "alice@example.com";

struct Env {
    t: TestEnv,
    app: Router,
}

fn env_with(change: impl FnOnce(&mut AppConfig)) -> Env {
    let t = TestEnv::builder(USER).config(change).build();
    let app = create_router(t.services.clone());
    Env { t, app }
}

fn env() -> Env {
    env_with(|_| {})
}

impl Env {
    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-requested-with", "XMLHttpRequest")
            .header("content-type", "application/json");
        for (name, value) in self.t.auth_headers() {
            req = req.header(name, value);
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let res = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn meeting(&self, guests: &[&str], extra: Value) -> (StatusCode, Value) {
        let mut body = json!({
            "title": "Planning",
            "start_time": "2027-03-01T09:00:00",
            "end_time": "2027-03-01T10:00:00",
            "attendees": serde_json::to_string(guests).unwrap(),
        });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.call("POST", "/api/calendar/events", Some(body)).await
    }

    /// The outgoing iTIP log: (method, recipients, target).
    fn sent(&self) -> Vec<(String, i64, String)> {
        let conn = test_open_db(&self.t.data, &self.t.hash);
        conn.prepare("SELECT method, recipients, target FROM itip_log WHERE direction = 'out' ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

#[tokio::test]
async fn saving_a_meeting_queues_invitations_and_says_so() {
    let e = env();
    let (status, v) = e.meeting(&["bob@example.com", "carol@example.com"], json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["invitations"]["status"], "queued", "{v}");
    assert_eq!(v["invitations"]["guests"], 2);
    assert_eq!(v["invitations"]["method"], "REQUEST");
    assert_eq!(v["invitations"]["from"], USER);
    assert_eq!(v["organizer"], USER, "the user organizes it now");
    assert_eq!(e.sent(), [("REQUEST".to_string(), 2, id.clone())]);

    // The guests and their answers are part of the event.
    let (_, got) = e.call("GET", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!(got["guests"], json!([{ "email": "bob@example.com", "partstat": "NEEDS-ACTION" }, { "email": "carol@example.com", "partstat": "NEEDS-ACTION" }]));

    // A new title: an update; "don't send this time": nothing.
    let (status, v) = e.call("PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "title": "Planning 2027" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["status"], "queued");
    let (_, v) = e.call("PUT", &format!("/api/calendar/events/{id}?quiet=true"), Some(json!({ "title": "Planning 2028" }))).await;
    assert_eq!(v["invitations"]["status"], "skipped", "{v}");
    assert_eq!(e.sent().len(), 2);

    // Deleted: the guests get a cancellation.
    let (status, _) = e.call("DELETE", &format!("/api/calendar/events/{id}"), None).await;
    assert!(status.is_success());
    assert_eq!(e.sent().last().unwrap().0, "CANCEL");
}

#[tokio::test]
async fn an_event_without_guests_sends_nothing_and_says_nothing() {
    let e = env();
    let (status, v) = e.meeting(&[], json!({})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(v.get("invitations").is_none(), "{v}");
    assert!(e.sent().is_empty());
}

#[tokio::test]
async fn dont_send_keeps_the_meeting_but_mails_nobody() {
    let e = env();
    let (status, v) = e.meeting(&["bob@example.com"], json!({ "quiet": true })).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(v["invitations"]["status"], "skipped");
    assert!(e.sent().is_empty());
}

#[tokio::test]
async fn deleting_without_emailing_the_guests_queues_no_cancellation() {
    let e = env();
    let (_, v) = e.meeting(&["bob@example.com"], json!({})).await;
    let id = v["id"].as_str().unwrap().to_string();
    let (status, v) = e.call("DELETE", &format!("/api/calendar/events/{id}?quiet=true"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "deleted");
    assert_eq!(v["invitations"]["status"], "skipped", "{v}");
    assert_eq!(e.sent(), [("REQUEST".to_string(), 1, id.clone())], "only the invitation");
    let (status, _) = e.call("GET", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the event is gone all the same");

    // Emailing them (the default): a cancellation in the outbox.
    let (_, v) = e.meeting(&["bob@example.com", "carol@example.com"], json!({})).await;
    let id = v["id"].as_str().unwrap().to_string();
    let (status, v) = e.call("DELETE", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!((v["invitations"]["status"].as_str(), v["invitations"]["method"].as_str()), (Some("queued"), Some("CANCEL")), "{v}");
    assert_eq!(e.sent().last().unwrap(), &("CANCEL".to_string(), 2, id));
}

#[tokio::test]
async fn deleting_an_occurrence_or_a_series_can_skip_the_cancellation() {
    let e = env();
    let (status, v) = e.meeting(&["bob@example.com"], json!({ "recurrence_rule": "FREQ=DAILY;COUNT=5" })).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    let master = v["id"].as_str().unwrap().to_string();
    let occurrence = |day: u32| crate::db::calendar::occurrence_id(&master, &format!("2027-03-0{day}T09:00:00"));
    let methods = |e: &Env| e.sent().into_iter().map(|(m, _, _)| m).collect::<Vec<_>>();
    assert_eq!(methods(&e), ["REQUEST"]);

    // One occurrence, quietly: nothing; then another, told: a cancellation.
    let (status, v) = e.call("DELETE", &format!("/api/calendar/events/{}?scope=this&quiet=true", occurrence(2)), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["status"], "skipped", "{v}");
    assert_eq!(methods(&e), ["REQUEST"]);
    let (status, v) = e.call("DELETE", &format!("/api/calendar/events/{}?scope=this", occurrence(3)), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["status"], "queued", "{v}");
    assert_eq!(methods(&e), ["REQUEST", "CANCEL"]);

    // The whole series, quietly: nothing more.
    let (status, v) = e.call("DELETE", &format!("/api/calendar/events/{}?scope=all&quiet=true", occurrence(4)), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["status"], "skipped", "{v}");
    assert_eq!(methods(&e), ["REQUEST", "CANCEL"]);
    let (status, _) = e.call("GET", &format!("/api/calendar/events/{master}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A series deleted with its guests told: a cancellation of the whole of it.
    let (_, v) = e.meeting(&["bob@example.com"], json!({ "recurrence_rule": "FREQ=WEEKLY;COUNT=3" })).await;
    let master = v["id"].as_str().unwrap().to_string();
    let (status, v) = e.call("DELETE", &format!("/api/calendar/events/{master}?scope=all"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(e.sent().last().unwrap(), &("CANCEL".to_string(), 1, master));
}

#[tokio::test]
async fn more_than_a_hundred_guests_is_refused() {
    let e = env();
    let many: Vec<String> = (0..=crate::calendar::scheduling::MAX_GUESTS).map(|i| format!("guest{i}@example.com")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let (status, v) = e.meeting(&many, json!({})).await;
    assert_eq!((status, v["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("CALENDAR_TOO_MANY_GUESTS")), "{v}");
    assert!(e.sent().is_empty());
}

#[tokio::test]
async fn a_uid_that_cannot_be_an_icalendar_line_is_refused() {
    let e = env();
    for bad in ["two\r\nATTENDEE:mailto:eve@example.com".to_string(), "x".repeat(256)] {
        let (status, v) = e.meeting(&["bob@example.com"], json!({ "source_uid": bad })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    }
    assert!(e.sent().is_empty());
    let (status, v) = e.meeting(&["bob@example.com"], json!({ "source_uid": "meeting-1@example.com" })).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
}

#[tokio::test]
async fn the_demo_never_mails_guests() {
    let e = env_with(|c| c.demo.mode = true);
    let (status, v) = e.meeting(&["bob@example.com"], json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{v}");
    assert_eq!((v["invitations"]["status"].as_str(), v["invitations"]["code"].as_str()), (Some("refused"), Some("CALENDAR_INVITES_DEMO")));
    assert!(e.sent().is_empty());
    let (_, info) = e.call("GET", "/api/calendar/scheduling", None).await;
    assert_eq!(info["demo"], true);
}

#[tokio::test]
async fn a_calendar_sends_as_its_organizer_identity() {
    let e = env();
    let work = {
        let conn = test_open_db(&e.t.data, &e.t.hash);
        conn.execute("INSERT INTO identities (display_name, email) VALUES ('Alice', 'alice@work.example')", []).unwrap();
        conn.last_insert_rowid()
    };
    let (status, info) = e.call("GET", "/api/calendar/scheduling?calendar=1", None).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!((info["by"].as_str(), info["from"]["email"].as_str()), (Some("rave"), Some(USER)));
    assert_eq!(info["limits"], json!({ "per_hour": 200, "per_day": 1000, "guests": 100 }));

    let (status, v) = e.call("PUT", "/api/calendar/calendars/1", Some(json!({ "organizer_identity_id": work }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["organizer_identity_id"], work);
    let (_, info) = e.call("GET", "/api/calendar/scheduling?calendar=1", None).await;
    assert_eq!(info["from"]["email"], "alice@work.example");
    let (_, v) = e.meeting(&["bob@example.com"], json!({})).await;
    assert_eq!(v["invitations"]["from"], "alice@work.example");
    assert_eq!(v["organizer"], "alice@work.example");

    let (status, v) = e.call("PUT", "/api/calendar/calendars/1", Some(json!({ "organizer_identity_id": 999 }))).await;
    assert_eq!((status, v["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("CALENDAR_ORGANIZER_INVALID")));
}
