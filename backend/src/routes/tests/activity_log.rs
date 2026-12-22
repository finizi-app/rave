//! The Activity log (`routes::activity_log`) through the router: each user
//! reads only their own entries, filters, paging, the messages of an entry,
//! and the retention setting. Recording is tested in `db::activity_log`.

use super::*;
use crate::db::activity_log::{self as al, MessageRow, NewEntry};

fn seed(data_dir: &str, user_hash: &str, account: &str, name: &str, subject: &str) -> i64 {
    let conn = test_open_db(data_dir, user_hash);
    let now = chrono::Utc::now().timestamp();
    let entry = NewEntry {
        source: "account".into(),
        source_id: account.into(),
        source_name: name.into(),
        kind: "cleanup".into(),
        trigger: "schedule".into(),
        outcome: "ok".into(),
        details: serde_json::json!({ "policy": { "days": 30 } }),
        ..NewEntry::default()
    };
    let id = al::insert(&conn, &entry, now - 60).unwrap();
    let row = MessageRow { status: "moved".into(), from_folder: Some("INBOX".into()), to_folder: Some("Trash".into()), subject: subject.into(), sender: "carol@example.com".into(), date: String::new(), message_id: Some("<m@example.com>".into()) };
    al::add_messages(&conn, id, &[row], now - 60).unwrap();
    let fetch = NewEntry { kind: "fetch".into(), trigger: "manual".into(), details: serde_json::json!({}), ..entry };
    al::insert(&conn, &fetch, now - 30).unwrap();
    id
}

#[tokio::test]
async fn each_user_sees_only_their_own_activity() {
    let data_dir = TempDir::new().unwrap();
    let dir = data_dir.path().to_str().unwrap();
    let static_dir = setup_static_dir();
    let config = test_config(static_dir.path().to_str().unwrap());
    let store = test_store();
    let alice = crate::auth::user_data::hash_email("alice@example.com");
    let bob = crate::auth::user_data::hash_email("bob@example.com");
    provision_user_db(dir, &alice);
    provision_user_db(dir, &bob);
    seed(dir, &alice, "1", "Alice at work", "Quarterly report");
    let bobs = seed(dir, &bob, "7", "Bob's mail", "Bob's secret plans");
    // Alice's database has no entry with the id of Bob's.
    test_open_db(dir, &alice).execute("DELETE FROM activity_log WHERE id = ?1", [bobs]).unwrap();
    let (b, a, t) = setup_test_account(&store, "alice@example.com");
    let app = create_router(AppServices { config, store, db_pool_manager: test_db_pool_manager(dir), ..test_services("/tmp") });
    let auth = (b.as_str(), a.as_str(), t.as_str());

    let (status, json) = send_json(app.clone(), "GET", "/api/activity", None, auth).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let text = json.to_string();
    assert!(!text.contains("Bob"), "nothing of another user's: {text}");
    let entries = json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "Alice's fetch only: her cleanup was removed, {json}");
    assert_eq!(entries[0]["kind"], "fetch");

    let (status, _) = send_json(app.clone(), "GET", &format!("/api/activity/{bobs}/messages"), None, auth).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another user's entry is not found");

    let (_, json) = send_json(app.clone(), "GET", "/api/activity/sources", None, auth).await;
    assert_eq!(json["sources"], serde_json::json!([{ "source": "account", "id": "1", "name": "Alice at work" }]));

    // Retention: 14 days by default, 1–365.
    let (_, json) = send_json(app.clone(), "GET", "/api/settings/activity", None, auth).await;
    assert_eq!(json["retention_days"], 14);
    let (status, _) = send_json(app.clone(), "PUT", "/api/settings/activity", Some(r#"{"retention_days":0}"#.into()), auth).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, json) = send_json(app.clone(), "PUT", "/api/settings/activity", Some(r#"{"retention_days":30}"#.into()), auth).await;
    assert_eq!((status, json["retention_days"].as_u64()), (StatusCode::OK, Some(30)));
    let (_, json) = send_json(app, "GET", "/api/settings/activity", None, auth).await;
    assert_eq!(json["retention_days"], 30);
    let bob_days = al::retention_days(&test_open_db(dir, &bob)).unwrap();
    assert_eq!(bob_days, 14, "another user's setting is their own");
}

#[tokio::test]
async fn filters_paging_and_messages() {
    let data_dir = TempDir::new().unwrap();
    let dir = data_dir.path().to_str().unwrap();
    let static_dir = setup_static_dir();
    let config = test_config(static_dir.path().to_str().unwrap());
    let store = test_store();
    let alice = crate::auth::user_data::hash_email("alice@example.com");
    provision_user_db(dir, &alice);
    let cleanup = seed(dir, &alice, "1", "Work", "Quarterly report");
    seed(dir, &alice, "2", "Home", "Holiday photos");
    let (b, a, t) = setup_test_account(&store, "alice@example.com");
    let app = create_router(AppServices { config, store, db_pool_manager: test_db_pool_manager(dir), ..test_services("/tmp") });
    let auth = (b.as_str(), a.as_str(), t.as_str());

    let (_, json) = send_json(app.clone(), "GET", "/api/activity?source=account:1", None, auth).await;
    let entries = json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e["source_id"] == "1"), "only that account: {json}");
    // Newest first.
    assert!(entries[0]["at"].as_i64() >= entries[1]["at"].as_i64());

    let (_, json) = send_json(app.clone(), "GET", "/api/activity?changes=true", None, auth).await;
    let entries = json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "the two cleanups");
    assert!(entries.iter().all(|e| e["kind"] == "cleanup" && e["changes"] == 1));
    assert_eq!(entries.iter().find(|e| e["id"] == cleanup).unwrap()["details"]["policy"]["days"], 30, "the policy then");

    let (_, json) = send_json(app.clone(), "GET", "/api/activity?q=quarterly", None, auth).await;
    let entries = json["entries"].as_array().unwrap();
    assert_eq!((entries.len(), entries[0]["id"].as_i64()), (1, Some(cleanup)), "found by a message's subject");
    let (_, json) = send_json(app.clone(), "GET", "/api/activity?kind=fetch&outcome=ok", None, auth).await;
    assert_eq!(json["entries"].as_array().unwrap().len(), 2);

    // A page at a time.
    let (_, json) = send_json(app.clone(), "GET", "/api/activity?limit=3", None, auth).await;
    assert_eq!(json["entries"].as_array().unwrap().len(), 3);
    let next = json["next"].as_str().unwrap().to_string();
    let (_, json) = send_json(app.clone(), "GET", &format!("/api/activity?limit=3&cursor={next}"), None, auth).await;
    assert_eq!(json["entries"].as_array().unwrap().len(), 1);
    assert!(json["next"].is_null());

    let (status, json) = send_json(app.clone(), "GET", &format!("/api/activity/{cleanup}/messages"), None, auth).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["messages"][0]["subject"], "Quarterly report");
    assert_eq!(json["messages"][0]["to_folder"], "Trash");

    for bad in ["/api/activity?kind=x;y", "/api/activity?cursor=nope", "/api/activity?source=a:b:c%00"] {
        let (status, _) = send_json(app.clone(), "GET", bad, None, auth).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
}
