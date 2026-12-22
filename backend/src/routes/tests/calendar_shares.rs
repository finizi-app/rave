//! Calendar sharing (#170, `calendar::sharing`) through the router with
//! three users: alice owns a calendar, bob and carol are members or not.
//! Every route answers a non-member as if the calendar did not exist; a
//! read member cannot write; only an event's organizer moves an event with
//! guests; removing a member or lowering their role ends their access at
//! once (an open WebSocket gets nothing more); a disabled owner's calendar
//! is unavailable; the owner's other calendars are never reached.

use super::*;
use serde_json::{Value, json};

use crate::realtime::events::MailEvent;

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

async fn env() -> Env {
    let t = TestEnv::builder(ALICE).build();
    let alice = (t.auth.clone(), t.hash.clone());
    let bob = t.add_user(BOB);
    let carol = t.add_user(CAROL);
    let services = t.services.clone();
    // All three have signed in to this Rave (the server database knows them).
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

    /// Alice's calendar "Family" with one event, and an event in her
    /// default calendar (never shared): (calendar, family event, private event).
    async fn family(&self) -> (i64, String, String) {
        let (status, v) = self.call(&self.alice, "POST", "/api/calendar/calendars", Some(json!({ "name": "Family", "color": "green" }))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        let cal = v["id"].as_i64().unwrap();
        let fam = self.event(&self.alice, json!({ "title": "Dinner", "calendar": cal, "reminder_minutes": 10 })).await;
        let private = self.event(&self.alice, json!({ "title": "Doctor" })).await;
        (cal, fam["id"].as_str().unwrap().to_string(), private["id"].as_str().unwrap().to_string())
    }

    async fn event(&self, who: &(Auth, String), extra: Value) -> Value {
        let mut body = json!({ "start_time": "2027-03-01T09:00:00", "end_time": "2027-03-01T10:00:00" });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (status, v) = self.call(who, "POST", "/api/calendar/events", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v
    }

    /// Alice shares `cal` with `login`; the share id.
    async fn share(&self, cal: i64, login: &str, role: &str) -> String {
        let (status, v) = self.call(&self.alice, "POST", &format!("/api/calendar/calendars/{cal}/members"), Some(json!({ "login": login, "role": role }))).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v["share"].as_str().unwrap().to_string()
    }

    async fn events(&self, who: &(Auth, String)) -> Vec<Value> {
        let (status, v) = self.call(who, "GET", "/api/calendar/events?start=2027-03-01T00:00:00&end=2027-03-02T00:00:00", None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["events"].as_array().unwrap().clone()
    }

    async fn shared_with(&self, who: &(Auth, String)) -> Vec<Value> {
        let (status, v) = self.call(who, "GET", "/api/calendar/calendars", None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["shared_with_me"].as_array().unwrap().clone()
    }

    fn sharing(&self) -> crate::calendar::sharing::Env {
        crate::calendar::sharing::Env::of(&self.services)
    }
}

fn code(v: &Value) -> &str {
    v["error"]["code"].as_str().unwrap_or_default()
}

fn titles(events: &[Value]) -> Vec<&str> {
    let mut t: Vec<&str> = events.iter().map(|e| e["title"].as_str().unwrap()).collect();
    t.sort_unstable();
    t
}

#[tokio::test]
async fn a_shared_calendar_shows_to_its_member_and_to_nobody_else() {
    let e = env().await;
    let (cal, fam, private) = e.family().await;
    let sid = e.share(cal, " Bob@Example.com ", "read").await;

    let mine = e.shared_with(&e.bob).await;
    assert_eq!(mine.len(), 1);
    let s = &mine[0];
    assert_eq!((s["share"].as_str(), s["owner_login"].as_str(), s["name"].as_str()), (Some(sid.as_str()), Some(ALICE), Some("Family")));
    assert_eq!((s["role"].as_str(), s["color"].as_str(), s["available"].as_bool()), (Some("read"), Some("green"), Some(true)));
    assert!(e.shared_with(&e.carol).await.is_empty());
    // The owner sees how many members it has.
    let (_, v) = e.call(&e.alice, "GET", "/api/calendar/calendars", None).await;
    let own: Vec<(i64, i64)> = v["own"].as_array().unwrap().iter().map(|c| (c["id"].as_i64().unwrap(), c["members"].as_i64().unwrap())).collect();
    assert_eq!(own, [(1, 0), (cal, 1)]);

    // Bob sees the shared calendar's event (read-only, his ids), never Alice's other calendar.
    let events = e.events(&e.bob).await;
    assert_eq!(titles(&events), ["Dinner"]);
    let ev = &events[0];
    let id = format!("share:{sid}:{fam}");
    assert_eq!(ev["id"], id);
    assert_eq!((ev["source"].as_str(), ev["calendars"][0].as_str()), (Some("shared-readonly"), Some(format!("share:{sid}").as_str())));
    assert_eq!((ev["shared"]["owner"].as_str(), ev["shared"]["can_edit"].as_bool()), (Some(ALICE), Some(false)));
    assert!(ev.get("calendar_id").is_none() && ev.get("source_message_uid").is_none_or(Value::is_null));
    let (status, got) = e.call(&e.bob, "GET", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!((status, got["title"].as_str()), (StatusCode::OK, Some("Dinner")));
    // An id of the owner's other calendar through the share: as missing.
    let (status, _) = e.call(&e.bob, "GET", &format!("/api/calendar/events/share:{sid}:{private}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = e.call(&e.bob, "GET", &format!("/api/calendar/events/{private}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The owner's own view is unchanged (bare ids).
    assert_eq!(titles(&e.events(&e.alice).await), ["Dinner", "Doctor"]);

    // Carol, not a member: every route answers as for a calendar that is not there.
    let refused: [(&str, String, Option<Value>); 8] = [
        ("GET", format!("/api/calendar/events/{id}"), None),
        ("PUT", format!("/api/calendar/events/{id}"), Some(json!({ "title": "x" }))),
        ("DELETE", format!("/api/calendar/events/{id}"), None),
        ("POST", "/api/calendar/events".to_string(), Some(json!({ "title": "x", "start_time": "2027-03-01T09:00:00", "end_time": "2027-03-01T10:00:00", "shared": sid }))),
        ("PUT", format!("/api/calendar/shared/{sid}"), Some(json!({ "color": "red" }))),
        ("DELETE", format!("/api/calendar/shared/{sid}"), None),
        ("GET", format!("/api/calendar/calendars/{cal}/members"), None),
        ("DELETE", format!("/api/calendar/calendars/{cal}/members/{sid}"), None),
    ];
    for (method, uri, body) in refused {
        let (status, v) = e.call(&e.carol, method, &uri, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {v}");
    }
    let (status, _) = e.call(&e.carol, "GET", &format!("/api/calendar/calendars/{cal}/log"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Bob, a member, cannot manage members (his ids are his own calendars).
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/calendars/{cal}/members/{sid}"), Some(json!({ "role": "write" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(e.events(&e.carol).await.is_empty());
    let (status, _) = e.call(&e.carol, "GET", "/api/calendar/events/share:nothex:1", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn members_are_users_of_this_server_with_a_role_that_can_be_given() {
    let e = env().await;
    let (cal, _, _) = e.family().await;
    let ee = &e;
    let add = move |login: &'static str, role: &'static str| {
        let uri = format!("/api/calendar/calendars/{cal}/members");
        async move { ee.call(&ee.alice, "POST", &uri, Some(json!({ "login": login, "role": role }))).await }
    };
    let (status, v) = add("nobody@example.com", "read").await;
    assert_eq!((status, code(&v)), (StatusCode::NOT_FOUND, "CALENDAR_SHARE_USER_NOT_FOUND"));
    let (status, v) = add(ALICE, "read").await;
    assert_eq!((status, code(&v)), (StatusCode::BAD_REQUEST, "CALENDAR_SHARE_SELF"));
    // Free/busy only can be given (#20); taken back again for what follows.
    let (status, fb) = add(BOB, "freebusy").await;
    assert_eq!((status, fb["role"].as_str()), (StatusCode::CREATED, Some("freebusy")), "{fb}");
    let (status, _) = e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{cal}/members/{}", fb["share"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = add(BOB, "owner").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A calendar that is not hers.
    let (status, v) = e.call(&e.alice, "POST", "/api/calendar/calendars/999/members", Some(json!({ "login": BOB }))).await;
    assert_eq!((status, code(&v)), (StatusCode::NOT_FOUND, "CALENDAR_NOT_FOUND"));
    // A disabled user is not one to share with (one answer for all).
    let carol = e.carol.1.clone();
    crate::db::server::with_server_db(&e.services.server_db, move |c| {
        c.execute("UPDATE users SET disabled_at = 5 WHERE user_hash = ?1", [carol]).map(|_| ()).map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    let (status, v) = add(CAROL, "read").await;
    assert_eq!((status, code(&v)), (StatusCode::NOT_FOUND, "CALENDAR_SHARE_USER_NOT_FOUND"));
    // Sharing twice keeps the one share.
    let (status, a) = add(BOB, "write").await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, b) = add(BOB, "read").await;
    assert_eq!((a["share"].clone(), b["role"].as_str()), (b["share"].clone(), Some("write")));
    let (status, v) = e.call(&e.alice, "GET", &format!("/api/calendar/calendars/{cal}/members"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["members"].as_array().unwrap().len(), 1);
    assert_eq!(v["members"][0]["login"], BOB);
    let (_, v) = e.call(&e.alice, "GET", &format!("/api/calendar/calendars/{cal}/log"), None).await;
    assert_eq!(v["log"][0]["event"], "added");
}

#[tokio::test]
async fn a_read_member_reads_and_a_write_member_writes_into_the_owners_calendar() {
    let e = env().await;
    let (cal, fam, _) = e.family().await;
    let sid = e.share(cal, BOB, "read").await;
    let id = format!("share:{sid}:{fam}");
    let new = json!({ "title": "Swim", "start_time": "2027-03-01T15:00:00", "end_time": "2027-03-01T16:00:00", "shared": sid });
    let (status, v) = e.call(&e.bob, "POST", "/api/calendar/events", Some(new.clone())).await;
    assert_eq!((status, code(&v)), (StatusCode::FORBIDDEN, "CALENDAR_READ_ONLY"));
    let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "title": "Mine now" }))).await;
    assert_eq!((status, code(&v)), (StatusCode::FORBIDDEN, "CALENDAR_READ_ONLY"));
    let (status, _) = e.call(&e.bob, "DELETE", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{cal}/members/{sid}"), Some(json!({ "role": "write" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, made) = e.call(&e.bob, "POST", "/api/calendar/events", Some(new)).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert!(made["id"].as_str().unwrap().starts_with(&format!("share:{sid}:")));
    assert_eq!((made["source"].as_str(), made["updated_by"].as_str()), (Some("shared"), Some(BOB)));
    // It is Alice's event, in that calendar, made by Bob.
    let theirs: Vec<Value> = e.events(&e.alice).await.into_iter().filter(|v| v["title"] == "Swim").collect();
    assert_eq!((theirs[0]["calendar_id"].as_i64(), theirs[0]["updated_by"].as_str()), (Some(cal), Some(BOB)));
    // Changing the title and moving it; the event's colour and reminder are not his to change.
    let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "title": "Family dinner", "start_time": "2027-03-01T18:00:00", "end_time": "2027-03-01T19:00:00", "color": "red", "reminder_minutes": 60 }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, own) = e.call(&e.alice, "GET", &format!("/api/calendar/events/{fam}"), None).await;
    assert_eq!((own["title"].as_str(), own["start_time"].as_str()), (Some("Family dinner"), Some("2027-03-01T18:00:00")));
    assert_eq!((own["color"].as_str(), own["reminder_minutes"].as_i64()), (Some("green"), Some(10)));
    // A member cannot move it to another calendar of the owner's (nor their own).
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "calendar_id": 1 }))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, own) = e.call(&e.alice, "GET", &format!("/api/calendar/events/{fam}"), None).await;
    assert_eq!(own["calendar_id"].as_i64(), Some(cal));
    let (status, _) = e.call(&e.bob, "DELETE", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = e.call(&e.alice, "GET", &format!("/api/calendar/events/{fam}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn only_its_organizer_moves_or_deletes_a_shared_event_with_guests() {
    let e = env().await;
    let (cal, _, _) = e.family().await;
    let bob_share = e.share(cal, BOB, "write").await;
    let carol_share = e.share(cal, CAROL, "write").await;
    let made = e.event(&e.bob, json!({ "title": "Party", "shared": bob_share, "attendees": "[\"guest@example.org\"]" })).await;
    let owner_id = made["id"].as_str().unwrap().rsplit(':').next().unwrap().to_string();
    let as_carol = format!("/api/calendar/events/share:{carol_share}:{owner_id}");
    let as_bob = format!("/api/calendar/events/share:{bob_share}:{owner_id}");
    let as_alice = format!("/api/calendar/events/{owner_id}");

    // Carol sees it locked; the title and notes are hers to change.
    let (_, seen) = e.call(&e.carol, "GET", &as_carol, None).await;
    assert_eq!((seen["shared"]["times_locked"].as_bool(), seen["shared"]["organizer"].as_str()), (Some(true), Some(BOB)));
    let (status, v) = e.call(&e.carol, "PUT", &as_carol, Some(json!({ "title": "Big party", "description": "Bring snacks" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    for change in [json!({ "start_time": "2027-03-01T11:00:00" }), json!({ "attendees": "[]" }), json!({ "recurrence_rule": "FREQ=WEEKLY" })] {
        let (status, v) = e.call(&e.carol, "PUT", &as_carol, Some(change.clone())).await;
        assert_eq!((status, code(&v)), (StatusCode::FORBIDDEN, "CALENDAR_NOT_ORGANIZER"), "{change}");
    }
    let (status, v) = e.call(&e.carol, "DELETE", &as_carol, None).await;
    assert_eq!((status, code(&v)), (StatusCode::FORBIDDEN, "CALENDAR_NOT_ORGANIZER"));
    // The owner neither moves it: it is Bob's meeting (she may delete it, below).
    let (status, _) = e.call(&e.alice, "PUT", &as_alice, Some(json!({ "start_time": "2027-03-01T11:00:00" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = e.call(&e.alice, "PUT", &as_alice, Some(json!({ "title": "Bob's party" }))).await;
    assert_eq!(status, StatusCode::OK);
    // Bob, its organizer, may.
    let (status, v) = e.call(&e.bob, "PUT", &as_bob, Some(json!({ "start_time": "2027-03-01T11:00:00", "end_time": "2027-03-01T12:00:00" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["shared"]["times_locked"].as_bool(), None, "not locked for its organizer");
    let (status, _) = e.call(&e.bob, "DELETE", &as_bob, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn editing_never_makes_a_member_the_organizer() {
    let e = env().await;
    let (cal, _, _) = e.family().await;
    let author = |id: &str| -> (Option<String>, Option<String>) {
        test_open_db(&e._t.data, &e.alice.1)
            .query_row("SELECT created_by, updated_by FROM calendar_events WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    };
    // A meeting from before V155 (no author): the owner's.
    let made = e.event(&e.alice, json!({ "title": "Board", "calendar": cal, "attendees": "[\"guest@example.org\"]" })).await;
    let id = made["id"].as_str().unwrap().to_string();
    test_open_db(&e._t.data, &e.alice.1).execute("UPDATE calendar_events SET created_by = NULL, updated_by = NULL WHERE id = ?1", [&id]).unwrap();
    let bob_share = e.share(cal, BOB, "write").await;
    let as_bob = format!("/api/calendar/events/share:{bob_share}:{id}");
    let (status, v) = e.call(&e.bob, "PUT", &as_bob, Some(json!({ "title": "Board (room 2)" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v.get("invitations").is_none(), "{v}");
    assert_eq!(author(&id), (None, Some(BOB.to_string())), "Bob changed it, he did not make it");
    assert!(itip_out(&e, &e.bob).is_empty());
    let (status, v) = e.call(&e.bob, "PUT", &as_bob, Some(json!({ "start_time": "2027-03-01T11:00:00", "end_time": "2027-03-01T12:00:00" }))).await;
    assert_eq!((status, code(&v)), (StatusCode::FORBIDDEN, "CALENDAR_NOT_ORGANIZER"));
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "start_time": "2027-03-01T11:00:00", "end_time": "2027-03-01T12:00:00" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["from"], ALICE, "{v}");

    // A series changed as a whole notes who changed it on its master.
    let series = e.event(&e.alice, json!({ "title": "Weekly", "calendar": cal, "recurrence_rule": "FREQ=WEEKLY;COUNT=3" })).await;
    let sid = series["id"].as_str().unwrap().to_string();
    let occurrence = crate::db::calendar::occurrence_id(&sid, "2027-03-08T09:00:00");
    let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/share:{bob_share}:{occurrence}?scope=all"), Some(json!({ "title": "Weekly (all)" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(author(&sid), (Some(ALICE.to_string()), Some(BOB.to_string())));
}

#[tokio::test]
async fn the_owner_keeps_the_meetings_of_members_who_left_and_may_delete_any() {
    let e = env().await;
    let (cal, _, _) = e.family().await;
    let bob_share = e.share(cal, BOB, "write").await;
    // Bob's own meeting is his while he may write the calendar; the owner may delete it.
    let bobs = e.event(&e.bob, json!({ "title": "Party", "shared": bob_share, "attendees": "[\"guest@example.org\"]" })).await;
    let bobs_id = bobs["id"].as_str().unwrap().rsplit(':').next().unwrap().to_string();
    let moved = json!({ "start_time": "2027-03-01T13:00:00", "end_time": "2027-03-01T14:00:00" });
    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{bobs_id}"), Some(moved.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other = e.event(&e.bob, json!({ "title": "Picnic", "shared": bob_share, "attendees": "[\"guest@example.org\"]" })).await;
    let other_id = other["id"].as_str().unwrap().rsplit(':').next().unwrap().to_string();
    let (status, v) = e.call(&e.alice, "DELETE", &format!("/api/calendar/events/{other_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    // Bob is removed: his meeting is Alice's now.
    let (status, _) = e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{cal}/members/{bob_share}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{bobs_id}"), Some(moved)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["from"], ALICE, "{v}");
    // Even with Carol as a writer now, it is not hers.
    let carol_share = e.share(cal, CAROL, "write").await;
    let (_, seen) = e.call(&e.carol, "GET", &format!("/api/calendar/events/share:{carol_share}:{bobs_id}"), None).await;
    assert_eq!(seen["shared"]["organizer"], ALICE, "{seen}");
}

/// What the member's open Rave has been told since the last call (waits a moment).
async fn told(rx: &mut tokio::sync::broadcast::Receiver<MailEvent>) -> Vec<(Vec<String>, Vec<String>)> {
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let MailEvent::CalendarChanged { calendars, removed } = ev {
            out.push((calendars, removed));
        }
    }
    out
}

#[tokio::test]
async fn changes_reach_every_member_at_once_and_removal_ends_access_at_once() {
    let e = env().await;
    let (cal, fam, _) = e.family().await;
    let bob_share = e.share(cal, BOB, "write").await;
    let carol_share = e.share(cal, CAROL, "read").await;
    let mut bob_rx = e.services.event_bus.subscribe(&e.bob.1).await;
    let mut carol_rx = e.services.event_bus.subscribe(&e.carol.1).await;
    let mut alice_rx = e.services.event_bus.subscribe(&e.alice.1).await;

    // The owner changes it: both members are told.
    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{fam}"), Some(json!({ "title": "Lunch" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(told(&mut bob_rx).await, [(vec![format!("share:{bob_share}")], vec![])]);
    assert_eq!(told(&mut carol_rx).await, [(vec![format!("share:{carol_share}")], vec![])]);
    assert_eq!(told(&mut alice_rx).await, [(vec![format!("rave:{cal}")], vec![])]);
    // A member changes it: the owner and the other member are told.
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/share:{bob_share}:{fam}"), Some(json!({ "title": "Brunch" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(told(&mut alice_rx).await, [(vec![format!("rave:{cal}")], vec![])]);
    assert_eq!(told(&mut carol_rx).await.len(), 1);
    told(&mut bob_rx).await;
    // A change to the owner's calendar that is not shared tells nobody else.
    e.event(&e.alice, json!({ "title": "Private" })).await;
    assert!(told(&mut bob_rx).await.is_empty() && told(&mut carol_rx).await.is_empty());

    // Lowering Bob's role: his next write is refused.
    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/calendars/{cal}/members/{bob_share}"), Some(json!({ "role": "read" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(told(&mut bob_rx).await, [(vec![format!("share:{bob_share}")], vec![])]);
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/share:{bob_share}:{fam}"), Some(json!({ "title": "x" }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Removing Bob: his open Rave drops it; nothing reaches him after.
    let (status, _) = e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{cal}/members/{bob_share}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(told(&mut bob_rx).await, [(vec![], vec![format!("share:{bob_share}")])]);
    let (status, _) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{fam}"), Some(json!({ "title": "Supper" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(told(&mut bob_rx).await.is_empty(), "a removed member's open Rave hears nothing more");
    assert_eq!(told(&mut carol_rx).await.len(), 1);
    let (status, _) = e.call(&e.bob, "GET", &format!("/api/calendar/events/share:{bob_share}:{fam}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(e.events(&e.bob).await.is_empty() && e.shared_with(&e.bob).await.is_empty());
    // Reminders are read per tick: none for him now.
    assert!(crate::calendar::sharing::due_reminders(&e.sharing(), &e.bob.1, 0, i64::MAX / 4).await.is_empty());
    let (_, v) = e.call(&e.alice, "GET", &format!("/api/calendar/calendars/{cal}/log"), None).await;
    let events: Vec<&str> = v["log"].as_array().unwrap().iter().map(|l| l["event"].as_str().unwrap()).collect();
    assert_eq!(events, ["removed", "role_changed", "added", "added"]);
}

#[tokio::test]
async fn a_disabled_owners_calendar_is_unavailable_and_a_deleted_owners_goes() {
    let e = env().await;
    let (cal, fam, _) = e.family().await;
    let sid = e.share(cal, BOB, "write").await;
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
    set_disabled(Some(5)).await;
    let list = e.shared_with(&e.bob).await;
    assert_eq!((list.len(), list[0]["available"].as_bool(), list[0]["name"].as_str()), (1, Some(false), Some("")));
    assert!(e.events(&e.bob).await.is_empty());
    let id = format!("share:{sid}:{fam}");
    let (status, _) = e.call(&e.bob, "GET", &format!("/api/calendar/events/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/{id}"), Some(json!({ "title": "x" }))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Enabled again: back as it was.
    set_disabled(None).await;
    assert_eq!(e.shared_with(&e.bob).await[0]["available"].as_bool(), Some(true));
    assert_eq!(titles(&e.events(&e.bob).await), ["Dinner"]);

    // The owner's data deleted: her shares go with it (no transfer yet).
    let alice = e.alice.1.clone();
    let owned = crate::db::server::with_server_db(&e.services.server_db, move |c| crate::calendar::sharing::forget_user(c, &alice, 9)).await.unwrap();
    assert_eq!(owned.len(), 1);
    assert!(e.shared_with(&e.bob).await.is_empty());
    assert!(e.events(&e.bob).await.is_empty());
}

#[tokio::test]
async fn a_member_chooses_their_colour_and_reminders_and_can_leave() {
    let e = env().await;
    let (cal, fam, _) = e.family().await;
    let sid = e.share(cal, BOB, "read").await;
    let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/shared/{sid}"), Some(json!({ "color": "red", "reminder": 30 }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let ev = &e.events(&e.bob).await[0];
    assert_eq!((ev["color"].as_str(), ev["reminder_minutes"].as_i64()), (Some("red"), Some(30)));
    // The owner's look is unchanged.
    let (_, own) = e.call(&e.alice, "GET", &format!("/api/calendar/events/{fam}"), None).await;
    assert_eq!((own["color"].as_str(), own["reminder_minutes"].as_i64()), (Some("green"), Some(10)));
    for bad in [json!({ "color": "#ff0000" }), json!({ "reminder": -5 }), json!({ "reminder": 999_999 })] {
        let (status, _) = e.call(&e.bob, "PUT", &format!("/api/calendar/shared/{sid}"), Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // Back to the calendar's colour; reminders off.
    let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/shared/{sid}"), Some(json!({ "color": null, "reminder": -1 }))).await;
    assert_eq!((status, v["color"].as_str(), v["reminder"].as_i64()), (StatusCode::OK, Some("green"), Some(-1)));
    assert!(e.events(&e.bob).await[0]["reminder_minutes"].is_null());

    let mut alice_rx = e.services.event_bus.subscribe(&e.alice.1).await;
    let (status, _) = e.call(&e.bob, "DELETE", &format!("/api/calendar/shared/{sid}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(told(&mut alice_rx).await, [(vec![format!("rave:{cal}")], vec![])]);
    assert!(e.shared_with(&e.bob).await.is_empty());
    let (_, v) = e.call(&e.alice, "GET", &format!("/api/calendar/calendars/{cal}/log"), None).await;
    assert_eq!((v["log"][0]["event"].as_str(), v["log"][0]["actor"].as_str()), (Some("left"), Some(BOB)));
}

#[tokio::test]
async fn deleting_a_shared_calendar_removes_its_members_first() {
    let e = env().await;
    let (cal, _, _) = e.family().await;
    let sid = e.share(cal, BOB, "read").await;
    let mut bob_rx = e.services.event_bus.subscribe(&e.bob.1).await;
    let (status, v) = e.call(&e.alice, "DELETE", &format!("/api/calendar/calendars/{cal}"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(told(&mut bob_rx).await, [(vec![], vec![format!("share:{sid}")])]);
    assert!(e.shared_with(&e.bob).await.is_empty());
    // The default cannot be deleted, so its members (none) are never touched.
    let (status, _) = e.call(&e.alice, "DELETE", "/api/calendar/calendars/1", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn shared_events_are_searched_and_remind_by_the_members_choice() {
    let e = env().await;
    let (cal, fam, _) = e.family().await;
    let sid = e.share(cal, BOB, "read").await;
    let (status, v) = e.call(&e.bob, "GET", "/api/search/all?q=dinner", None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let group = v["groups"].as_array().unwrap().iter().find(|g| g["kind"] == "calendar").unwrap();
    let ids: Vec<&str> = group["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [format!("share:{sid}:{fam}")]);
    let (_, v) = e.call(&e.bob, "GET", "/api/search/all?q=doctor", None).await;
    let group = v["groups"].as_array().unwrap().iter().find(|g| g["kind"] == "calendar").unwrap();
    assert!(group["items"].as_array().unwrap().is_empty(), "never the owner's other calendars");

    // Reminders: as the event says (10 minutes before 09:00 in the owner's zone, UTC here).
    let start = chrono::NaiveDate::from_ymd_opt(2027, 3, 1).unwrap().and_hms_opt(9, 0, 0).unwrap().and_utc().timestamp();
    let sharing = e.sharing();
    let due = |from: i64, to: i64| crate::calendar::sharing::due_reminders(&sharing, &e.bob.1, from, to);
    let r = due(start - 11 * 60, start - 9 * 60).await;
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].id.clone(), r[0].minutes_before), (format!("share:{sid}:{fam}"), 10));
    // His own choice: 60 minutes before every event, or none.
    e.call(&e.bob, "PUT", &format!("/api/calendar/shared/{sid}"), Some(json!({ "reminder": 60 }))).await;
    assert_eq!(due(start - 61 * 60, start - 59 * 60).await.len(), 1);
    assert!(due(start - 11 * 60, start - 9 * 60).await.is_empty());
    e.call(&e.bob, "PUT", &format!("/api/calendar/shared/{sid}"), Some(json!({ "reminder": -1 }))).await;
    assert!(due(start - 120 * 60, start).await.is_empty());
}

/// Agents (MCP) never reach a calendar shared with their user: the sharing
/// module refuses in an agent's task whatever the route.
#[tokio::test]
async fn an_agents_task_never_reaches_a_shared_calendar() {
    let e = env().await;
    let (cal, fam, _) = e.family().await;
    let sid = e.share(cal, BOB, "write").await;
    let env = e.sharing();
    let bob = e.bob.1.clone();
    let id = format!("share:{sid}:{fam}");
    let (listed, got, calendars) = crate::db::pool::as_agent(async {
        (
            crate::calendar::sharing::list_events(&env, &bob, "2027-03-01T00:00:00", "2027-03-02T00:00:00").await.unwrap(),
            crate::calendar::sharing::get_event(&env, &bob, &id).await,
            crate::calendar::sharing::shared_with_me(&env, &bob).await.unwrap(),
        )
    })
    .await;
    assert!(listed.is_empty() && calendars.is_empty());
    assert_eq!(got.unwrap_err(), crate::calendar::sharing::ShareError::NotFound);
    // Outside an agent's task the same calls reach it.
    assert_eq!(crate::calendar::sharing::list_events(&env, &bob, "2027-03-01T00:00:00", "2027-03-02T00:00:00").await.unwrap().len(), 1);
}

/// The outgoing iTIP log of one user: (method, recipients).
fn itip_out(e: &Env, who: &(Auth, String)) -> Vec<(String, i64)> {
    let conn = test_open_db(&e._t.data, &who.1);
    conn.prepare("SELECT method, recipients FROM itip_log WHERE direction = 'out' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn reply_mail(uid: &str, from: &str, id: &str) -> crate::calendar::scheduling::incoming::OwnedMail {
    crate::calendar::scheduling::incoming::OwnedMail {
        message_id: Some(format!("<{id}@example.org>")),
        raw_headers: format!("From: Guest <{from}>\r\nMessage-ID: <{id}@example.org>\r\n"),
        ics: format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nSEQUENCE:0\r\n\
             DTSTART:20270301T090000\r\nORGANIZER:mailto:bob@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
        dmarc_failed: false,
    }
}

#[tokio::test]
async fn a_members_meeting_is_mailed_only_from_its_organizer_and_answers_reach_the_owners_calendar() {
    use crate::calendar::scheduling::shared;
    let e = env().await;
    let (cal, _, _) = e.family().await;
    let bob_share = e.share(cal, BOB, "write").await;
    let carol_share = e.share(cal, CAROL, "write").await;

    // Bob makes a meeting in Alice's calendar: he organizes it, his account mails it.
    let made = e.event(&e.bob, json!({ "title": "Party", "shared": bob_share, "attendees": "[\"guest@example.org\",\"dave@example.net\"]" })).await;
    assert_eq!(made["invitations"]["status"], "queued", "{made}");
    assert_eq!((made["invitations"]["from"].as_str(), made["invitations"]["guests"].as_i64()), (Some(BOB), Some(2)));
    assert_eq!(made["shared"]["mails_guests"], true);
    assert_eq!(itip_out(&e, &e.bob), [("REQUEST".to_string(), 2)]);
    assert!(itip_out(&e, &e.alice).is_empty(), "nothing from the owner's account");
    let owner_id = made["id"].as_str().unwrap().rsplit(':').next().unwrap().to_string();
    let (uid, organizer, i_organize): (String, String, i64) = test_open_db(&e._t.data, &e.alice.1)
        .query_row("SELECT uid, organizer, i_organize FROM calendar_events WHERE id = ?1", [&owner_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    assert_eq!((organizer.as_str(), i_organize), (BOB, 1), "the event (in Alice's database) keeps its scheduling state");
    let calendar_part: String = test_open_db(&e._t.data, &e.bob.1).query_row("SELECT calendar FROM outbox", [], |r| r.get(0)).unwrap();
    assert!(calendar_part.contains("ORGANIZER") && calendar_part.contains("mailto:bob@example.com") && calendar_part.contains(&uid), "{calendar_part}");

    // Carol (a member) and Alice (the owner) change its title: nobody mails for Bob.
    let (status, v) = e.call(&e.carol, "PUT", &format!("/api/calendar/events/share:{carol_share}:{owner_id}"), Some(json!({ "title": "Big party" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v.get("invitations").is_none() && v["shared"].get("mails_guests").is_none(), "{v}");
    let (status, v) = e.call(&e.alice, "PUT", &format!("/api/calendar/events/{owner_id}"), Some(json!({ "title": "Bob's party" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v.get("invitations").is_none(), "{v}");
    assert!(itip_out(&e, &e.alice).is_empty() && itip_out(&e, &e.carol).is_empty());
    assert_eq!(itip_out(&e, &e.bob).len(), 1);

    // A guest's answer comes to Bob's mailbox and is recorded on the event in Alice's calendar.
    let env = e.sharing();
    let me = vec![BOB.to_string()];
    assert!(shared::reply_in_shared(&env, &e.carol.1, CAROL, vec![CAROL.into()], reply_mail(&uid, "guest@example.org", "r0")).await.is_none(), "not Carol's meeting");
    let wrong = shared::reply_in_shared(&env, &e.bob.1, BOB, me.clone(), reply_mail(&uid, "mallory@example.net", "r1")).await.unwrap();
    assert_eq!(wrong.outcome, "refused_sender");
    let a = shared::reply_in_shared(&env, &e.bob.1, BOB, me.clone(), reply_mail(&uid, "guest@example.org", "r2")).await.unwrap();
    assert_eq!((a.method.as_str(), a.outcome), ("REPLY", "applied"));
    let status: String = test_open_db(&e._t.data, &e.alice.1)
        .query_row("SELECT guest_status FROM calendar_events WHERE id = ?1", [&owner_id], |r| r.get(0))
        .unwrap();
    assert!(status.contains("guest@example.org") && status.contains("ACCEPTED"), "{status}");
    assert!(shared::reply_in_shared(&env, &e.bob.1, BOB, me, reply_mail(&uid, "guest@example.org", "r2")).await.is_none(), "applied once");

    // A meeting Alice makes in the calendar: hers, from her account; Bob's title change mails nobody.
    let hers = e.event(&e.alice, json!({ "title": "Lunch", "calendar": cal, "attendees": "[\"guest@example.org\"]" })).await;
    assert_eq!(hers["invitations"]["from"], ALICE, "{hers}");
    let hers_id = hers["id"].as_str().unwrap();
    let (status, v) = e.call(&e.bob, "PUT", &format!("/api/calendar/events/share:{bob_share}:{hers_id}"), Some(json!({ "title": "Long lunch" }))).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v.get("invitations").is_none(), "{v}");

    // Bob cancels his meeting: the cancellation goes from his account.
    let (status, v) = e.call(&e.bob, "DELETE", &format!("/api/calendar/events/share:{bob_share}:{owner_id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["invitations"]["method"], "CANCEL", "{v}");
    assert_eq!(itip_out(&e, &e.bob).iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), ["REQUEST", "CANCEL"]);
    assert_eq!(itip_out(&e, &e.alice).len(), 1, "only Alice's own Lunch");
}
