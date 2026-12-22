//! A shared mailbox's folders through every route that takes a folder:
//! someone who is not (or no longer) a member gets the same 404 as for a
//! folder that does not exist, a member who only reads may read and mark
//! read but gets 403 `SHARED_MAILBOX_READ_ONLY` for any change, and the
//! user's own features (archive as tags) refuse shared folders outright.

use super::*;
use crate::db::shared_mailboxes::Role;
use crate::shared_mailbox::names;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Need {
    Read,
    Change,
}

struct Case {
    method: &'static str,
    uri: String,
    body: Option<String>,
    need: Need,
}

/// Alice with the mailbox `owner`'s Inbox in her cache (UIDs 1 and 2),
/// her own INBOX, a tag, and her membership as `role` (`None`: removed).
async fn setup(data_dir: &TempDir, owner: &str, id: i64, role: Option<Role>) -> (axum::Router, (String, String, String), Vec<Case>) {
    let folder = format!("shared/{owner}");
    let (app, shared_id, b, a, t, user_hash) = setup_bulk_test_messages(data_dir, &folder);
    let conn = test_open_db(data_dir.path().to_str().unwrap(), &user_hash);
    crate::db::folders::upsert_folder(&conn, UpsertFolderParams { name: "INBOX", delimiter: None, parent: None, flags_csv: "", is_subscribed: true, total_count: 0, unread_count: 0, uid_validity: 0, highest_modseq: 0 })
        .unwrap();
    drop(conn);
    let inbox_id = crate::folder_cipher::FolderCipher::from_session_token(&t).encrypt("INBOX");
    names::note_owner(owner, id, "Team");
    // Bob is a member in every case, so the mailbox has members.
    names::note_member(owner, "bob@example.com", Some(Role::Send));
    names::note_member(owner, "alice@example.com", role);
    let auth = (b, a, t);
    let (status, json) = post_json(app.clone(), "/api/tags", r#"{"name":"Team work"}"#.into(), (&auth.0, &auth.1, &auth.2)).await;
    assert!(status.is_success(), "{json}");
    let tag = json["id"].as_str().unwrap().to_string();
    let (_, lists) = send_json(app.clone(), "GET", "/api/tasks/lists", None, (&auth.0, &auth.1, &auth.2)).await;
    let list = lists["lists"][0]["id"].as_i64().unwrap();

    let f = shared_id.to_string();
    let case = |method, uri: String, body: Option<String>, need| Case { method, uri, body, need };
    let cases = vec![
        case("GET", format!("/api/folders/{f}/messages"), None, Need::Read),
        case("GET", format!("/api/messages/{f}/1"), None, Need::Read),
        case("GET", format!("/api/messages/{f}/1/thread"), None, Need::Read),
        case("GET", format!("/api/messages/{f}/1/raw"), None, Need::Read),
        case("GET", format!("/api/messages/{f}/1/tags"), None, Need::Read),
        case("PATCH", format!("/api/messages/{f}/1/flags"), Some(r#"{"flags":["\\Seen"],"add":true}"#.into()), Need::Read),
        case("PATCH", format!("/api/messages/{f}/flags/bulk"), Some(r#"{"uids":[1],"flags":["\\Seen"],"add":false}"#.into()), Need::Read),
        case("PATCH", format!("/api/messages/{f}/1/flags"), Some(r#"{"flags":["\\Flagged"],"add":true}"#.into()), Need::Change),
        case("PATCH", format!("/api/messages/{f}/flags/bulk"), Some(r#"{"uids":[1],"flags":["\\Seen","\\Flagged"],"add":true}"#.into()), Need::Change),
        case("DELETE", format!("/api/messages/{f}/1"), None, Need::Change),
        case("POST", format!("/api/messages/{f}/delete/bulk"), Some(r#"{"uids":[1]}"#.into()), Need::Change),
        case("POST", "/api/messages/move".into(), Some(format!(r#"{{"from_folder":"{f}","to_folder":"{inbox_id}","uid":1}}"#)), Need::Change),
        case("POST", "/api/messages/move".into(), Some(format!(r#"{{"from_folder":"{inbox_id}","to_folder":"{f}","uid":1}}"#)), Need::Change),
        case("POST", "/api/messages/move/bulk".into(), Some(format!(r#"{{"from_folder":"{f}","to_folder":"{inbox_id}","uids":[1]}}"#)), Need::Change),
        case("POST", format!("/api/messages/{f}/1/report-spam"), None, Need::Read),
        // Takes the mailbox's address off a list: a change.
        case("POST", format!("/api/messages/{f}/1/unsubscribe"), None, Need::Change),
        case("POST", "/api/bulk-jobs/count".into(), Some(format!(r#"{{"folder":"{f}"}}"#)), Need::Read),
        case("POST", "/api/bulk-jobs".into(), Some(format!(r#"{{"set":{{"folder":"{f}"}},"action":"star"}}"#)), Need::Change),
        case("POST", "/api/bulk-jobs".into(), Some(format!(r#"{{"set":{{"folder":"{f}"}},"action":"trash","to":"{inbox_id}"}}"#)), Need::Change),
        case("POST", "/api/bulk-jobs".into(), Some(format!(r#"{{"set":{{"folder":"{inbox_id}"}},"action":"move","to":"{f}"}}"#)), Need::Change),
        case("POST", "/api/export/mbox".into(), Some(format!(r#"{{"kind":"folder","folder":"{f}"}}"#)), Need::Read),
        case("POST", "/api/export/mbox".into(), Some(format!(r#"{{"kind":"messages","messages":[{{"folder":"{f}","uid":1}}]}}"#)), Need::Read),
        case("POST", format!("/api/tags/{tag}/messages"), Some(format!(r#"{{"message_uid":1,"message_folder":"{f}"}}"#)), Need::Change),
        case("POST", format!("/api/tags/{tag}/messages/bulk"), Some(format!(r#"{{"messages":[{{"uid":1,"folder":"{f}"}}]}}"#)), Need::Change),
        case("DELETE", format!("/api/tags/{tag}/messages/{f}/1"), None, Need::Change),
        case("POST", "/api/search".into(), Some(format!(r#"{{"q":"Test","folder":"{f}"}}"#)), Need::Read),
        case("POST", "/api/tasks".into(), Some(format!(r#"{{"list_id":{list},"title":"Call back","mail":{{"folder_id":"{f}","uid":1}}}}"#)), Need::Read),
        case("POST", "/api/notebook/from-mail".into(), Some(format!(r#"{{"folder_id":"{f}","uid":1}}"#)), Need::Read),
    ];
    (app, auth, cases)
}

async fn call(app: &axum::Router, auth: &(String, String, String), c: &Case) -> (StatusCode, serde_json::Value) {
    send_json(app.clone(), c.method, &c.uri, c.body.clone(), (&auth.0, &auth.1, &auth.2)).await
}

fn refused(status: StatusCode, json: &serde_json::Value) -> bool {
    status == StatusCode::NOT_FOUND && json["error"]["message"] == "Folder not found"
}

fn read_only(status: StatusCode, json: &serde_json::Value) -> bool {
    status == StatusCode::FORBIDDEN && json["error"]["code"] == crate::error::codes::SHARED_MAILBOX_READ_ONLY
}

#[tokio::test]
async fn a_removed_member_gets_nothing_of_the_mailbox_on_any_route() {
    let data_dir = TempDir::new().unwrap();
    let (app, auth, cases) = setup(&data_dir, "access-removed@example.com", 9101, None).await;
    for c in &cases {
        let (status, json) = call(&app, &auth, c).await;
        assert!(refused(status, &json), "{} {} ({:?}): {status} {json}", c.method, c.uri, c.body);
    }
    // A search across folders leaves the mailbox's messages out.
    let (status, json) = post_json(app.clone(), "/api/search", r#"{"q":"Test"}"#.into(), (&auth.0, &auth.1, &auth.2)).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["total_count"], 0, "{json}");
}

#[tokio::test]
async fn a_member_who_only_reads_reads_and_marks_read_but_changes_nothing() {
    let data_dir = TempDir::new().unwrap();
    let (app, auth, cases) = setup(&data_dir, "access-reader@example.com", 9102, Some(Role::Read)).await;
    for c in &cases {
        let (status, json) = call(&app, &auth, c).await;
        let what = format!("{} {} ({:?}): {status} {json}", c.method, c.uri, c.body);
        match c.need {
            Need::Read => assert!(!refused(status, &json) && !read_only(status, &json), "allowed: {what}"),
            Need::Change => assert!(read_only(status, &json), "read only: {what}"),
        }
    }
}

#[tokio::test]
async fn a_member_who_may_send_may_change_it() {
    let data_dir = TempDir::new().unwrap();
    let (app, auth, cases) = setup(&data_dir, "access-sender@example.com", 9103, Some(Role::Send)).await;
    for c in &cases {
        let (status, json) = call(&app, &auth, c).await;
        assert!(!refused(status, &json) && !read_only(status, &json), "{} {} ({:?}): {status} {json}", c.method, c.uri, c.body);
    }
}

#[tokio::test]
async fn the_users_own_features_never_take_a_shared_mailbox() {
    let data_dir = TempDir::new().unwrap();
    let (app, auth, _) = setup(&data_dir, "access-personal@example.com", 9104, Some(Role::Send)).await;
    let f = crate::folder_cipher::FolderCipher::from_session_token(&auth.2).encrypt("shared/access-personal@example.com");
    let calls = [
        ("GET", format!("/api/folders/{f}/archive-as-tags"), None),
        ("POST", format!("/api/folders/{f}/archive-as-tags"), Some(r#"{"entries":[]}"#.to_string())),
        ("POST", "/api/mute".into(), Some(format!(r#"{{"folder_id":"{f}","uids":[1]}}"#))),
        ("POST", "/api/mute/unmute".into(), Some(format!(r#"{{"thread_ids":["<x@example.com>"],"folder_id":"{f}"}}"#))),
        ("POST", "/api/snooze".into(), Some(format!(r#"{{"folder_id":"{f}","uids":[1],"until":"2030-01-01T08:00:00Z"}}"#))),
        ("POST", "/api/follow-ups".into(), Some(format!(r#"{{"folder_id":"{f}","uid":1,"days":3}}"#))),
    ];
    for (method, uri, body) in calls {
        let (status, json) = send_json(app.clone(), method, &uri, body.clone(), (&auth.0, &auth.1, &auth.2)).await;
        assert_eq!(json["error"]["code"], crate::error::codes::SHARED_MAILBOX_PERSONAL, "{method} {uri} {body:?}: {status} {json}");
    }
}

#[tokio::test]
async fn conversations_and_links_across_folders_leave_out_a_mailbox_one_may_not_read() {
    let data_dir = TempDir::new().unwrap();
    let owner = "access-thread@example.com";
    let folder = format!("shared/{owner}");
    let (app, _, b, a, t, user_hash) = setup_bulk_test_messages(&data_dir, &folder);
    names::note_owner(owner, 9106, "Team");
    names::note_member(owner, "bob@example.com", Some(Role::Send));
    {
        let conn = test_open_db(data_dir.path().to_str().unwrap(), &user_hash);
        crate::db::folders::upsert_folder(&conn, UpsertFolderParams { name: "INBOX", delimiter: None, parent: None, flags_csv: "", is_subscribed: true, total_count: 0, unread_count: 0, uid_validity: 0, highest_modseq: 0 })
            .unwrap();
        // One conversation: its start in the mailbox and in her INBOX (a copy), her reply in INBOX.
        conn.execute("UPDATE messages SET message_id = '<team@example.com>' WHERE folder = ?1 AND uid = 1", [&folder]).unwrap();
        let msg = |message_id, in_reply_to| UpsertMessageParams { message_id: Some(message_id), in_reply_to, references_header: in_reply_to, subject: "Test 1", from_address: "a@b.com", from_name: "A", to_json: "[]", cc_json: "[]", date: "2024-01-01", date_epoch: 0, flags_csv: "", size: 0, has_attachments: false, snippet: "", reaction: None };
        crate::db::messages::upsert_message(&conn, "INBOX", 6, msg("<team@example.com>", None)).unwrap();
        crate::db::messages::upsert_message(&conn, "INBOX", 7, msg("<reply@example.com>", Some("<team@example.com>"))).unwrap();
    }
    let auth = (b.as_str(), a.as_str(), t.as_str());
    let inbox = crate::folder_cipher::FolderCipher::from_session_token(&t).encrypt("INBOX");
    let folders_of = |json: &serde_json::Value| -> Vec<String> {
        json["thread"].as_array().unwrap().iter().map(|m| m["folder_name"].as_str().unwrap_or_default().to_string()).collect()
    };
    let (status, json) = send_json(app.clone(), "GET", &format!("/api/messages/{inbox}/7/thread"), None, auth).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let folders = folders_of(&json);
    assert_eq!(folders.len(), 2, "{json}");
    assert!(!folders.iter().any(|f| f.contains("shared")), "{json}");

    let (status, json) = post_json(app.clone(), "/api/notebook/mail-link", r#"{"link":"mid:team@example.com"}"#.into(), auth).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["folder"], "INBOX", "{json}");

    // As a member she sees the whole conversation.
    names::note_member(owner, "alice@example.com", Some(Role::Read));
    let (_, json) = send_json(app.clone(), "GET", &format!("/api/messages/{inbox}/7/thread"), None, auth).await;
    assert_eq!(folders_of(&json).len(), 3, "{json}");
}

#[test]
fn an_accounts_mail_is_never_delivered_into_a_shared_mailbox() {
    names::note_owner("access-deliver@example.com", 9105, "Team");
    assert_eq!(crate::routes::fetch_accounts::deliver_folder(Some("shared/access-deliver@example.com/Inbox")), None);
    assert_eq!(crate::routes::fetch_accounts::deliver_folder(Some("Lists")), Some(Some("Lists".into())));
}
