//! Google Tasks against an in-process mock of the Tasks API v1: the scope
//! check, lists and tasks synced, writes three-way, and detaching.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxPath, Query as AxQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;

use super::*;
use crate::tasks::{update_with, Backends};

const USER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ALL_SCOPES: &str = "openid email https://www.googleapis.com/auth/calendar https://www.googleapis.com/auth/tasks";

#[derive(Default)]
struct Mock {
    /// list id → (title, tasks by id)
    lists: BTreeMap<String, (String, BTreeMap<String, Value>)>,
    seq: u64,
    /// (method, path, body)
    calls: Vec<(String, String, Value)>,
    /// Every call answered 403 insufficient scopes.
    no_scope: bool,
    /// Every call answered 403 with this body.
    refuse_with: Option<String>,
}

type Shared = Arc<Mutex<Mock>>;

impl Mock {
    fn task(&mut self, list: &str, id: &str, fields: Value) {
        self.seq += 1;
        let mut t = json!({ "id": id, "etag": format!("\"e{}\"", self.seq), "status": "needsAction", "position": format!("{:020}", self.seq) });
        if let (Some(o), Some(f)) = (t.as_object_mut(), fields.as_object()) {
            o.extend(f.clone());
        }
        self.lists.get_mut(list).unwrap().1.insert(id.to_string(), t);
    }
}

fn refuse(st: &Mock, headers: &HeaderMap) -> Option<Response> {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer token") {
        return Some(StatusCode::UNAUTHORIZED.into_response());
    }
    if let Some(body) = &st.refuse_with {
        return Some((StatusCode::FORBIDDEN, [("content-type", "application/json")], body.clone()).into_response());
    }
    st.no_scope.then(|| (StatusCode::FORBIDDEN, r#"{"error":{"status":"PERMISSION_DENIED","message":"Request had insufficient authentication scopes."}}"#).into_response())
}

async fn lists(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let st = st.lock().unwrap();
    if let Some(r) = refuse(&st, &headers) {
        return r;
    }
    let items: Vec<Value> = st.lists.iter().map(|(id, (title, _))| json!({ "id": id, "title": title })).collect();
    Json(json!({ "items": items })).into_response()
}

async fn tasks_of(State(st): State<Shared>, headers: HeaderMap, AxPath(list): AxPath<String>) -> Response {
    let st = st.lock().unwrap();
    if let Some(r) = refuse(&st, &headers) {
        return r;
    }
    match st.lists.get(&list) {
        Some((_, tasks)) => Json(json!({ "items": tasks.values().cloned().collect::<Vec<_>>() })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn insert(State(st): State<Shared>, headers: HeaderMap, AxPath(list): AxPath<String>, AxQuery(q): AxQuery<HashMap<String, String>>, Json(body): Json<Value>) -> Response {
    let mut st = st.lock().unwrap();
    if let Some(r) = refuse(&st, &headers) {
        return r;
    }
    st.calls.push(("POST".into(), format!("/lists/{list}/tasks"), body.clone()));
    if !st.lists.contains_key(&list) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let id = format!("g{}", st.seq + 100);
    let mut fields = body;
    if let Some(p) = q.get("parent") {
        fields["parent"] = json!(p);
    }
    st.task(&list, &id, fields);
    Json(st.lists[&list].1[&id].clone()).into_response()
}

async fn one(
    State(st): State<Shared>,
    headers: HeaderMap,
    method: axum::http::Method,
    AxPath((list, id)): AxPath<(String, String)>,
    body: Option<Json<Value>>,
) -> Response {
    let mut st = st.lock().unwrap();
    if let Some(r) = refuse(&st, &headers) {
        return r;
    }
    let body = body.map(|b| b.0).unwrap_or(Value::Null);
    st.calls.push((method.to_string(), format!("/lists/{list}/tasks/{id}"), body.clone()));
    let Some(current) = st.lists.get(&list).and_then(|l| l.1.get(&id)).cloned() else { return StatusCode::NOT_FOUND.into_response() };
    match method.as_str() {
        "GET" => Json(current).into_response(),
        "PATCH" => {
            let mut t = current;
            for (k, v) in body.as_object().cloned().unwrap_or_default() {
                if v.is_null() {
                    t.as_object_mut().unwrap().remove(&k);
                } else {
                    t[k.as_str()] = v;
                }
            }
            if t["status"] == "completed" && t.get("completed").is_none() {
                t["completed"] = json!("2027-03-01T10:00:00.000Z");
            }
            st.task(&list, &id, t);
            Json(st.lists[&list].1[&id].clone()).into_response()
        }
        "DELETE" => {
            st.lists.get_mut(&list).unwrap().1.remove(&id);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn move_task(State(st): State<Shared>, AxPath((list, id)): AxPath<(String, String)>, AxQuery(q): AxQuery<HashMap<String, String>>) -> Response {
    let mut st = st.lock().unwrap();
    st.calls.push(("POST".into(), format!("/lists/{list}/tasks/{id}/move"), json!(q)));
    let mut t = st.lists[&list].1[&id].clone();
    match q.get("parent") {
        Some(p) => t["parent"] = json!(p),
        None => {
            t.as_object_mut().unwrap().remove("parent");
        }
    }
    st.task(&list, &id, t);
    Json(st.lists[&list].1[&id].clone()).into_response()
}

async fn serve(mock: Mock) -> (String, Shared) {
    let shared: Shared = Arc::new(Mutex::new(mock));
    let app = axum::Router::new()
        .route("/users/@me/lists", get(lists))
        .route("/lists/{list}/tasks", get(tasks_of).post(insert))
        .route("/lists/{list}/tasks/{id}", get(one).patch(one).delete(one))
        .route("/lists/{list}/tasks/{id}/move", post(move_task))
        .with_state(Arc::clone(&shared));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), shared)
}

struct Fixture {
    _tmp: tempfile::TempDir,
    pool: Arc<db::pool::DbPoolManager>,
    g: GoogleCalendar,
    api: String,
}

impl Fixture {
    fn tasks(&self) -> GoogleTasks<'_> {
        GoogleTasks::with_api(&self.g, &self.api)
    }

    async fn all(&self) -> Vec<store::TaskView> {
        db::pool::with_user_db(&self.pool, USER, |c| store::tasks(c, &store::Filter::default())).await.unwrap()
    }

    async fn lists(&self) -> Vec<store::ListView> {
        db::pool::with_user_db(&self.pool, USER, store::lists).await.unwrap()
    }
}

fn standard() -> Mock {
    let mut m = Mock::default();
    m.lists.insert("L1".into(), ("My Tasks".into(), BTreeMap::new()));
    m.lists.insert("L2".into(), ("Groceries".into(), BTreeMap::new()));
    m.task("L1", "t1", json!({ "title": "File taxes", "notes": "Before May", "due": "2027-04-30T00:00:00.000Z" }));
    m.task("L1", "t2", json!({ "title": "Find receipts", "parent": "t1" }));
    m.task("L2", "t3", json!({ "title": "Coffee", "status": "completed", "completed": "2027-02-01T08:00:00.000Z" }));
    m
}

async fn fixture(mock: Mock, scopes: Option<&str>) -> (Fixture, Shared) {
    let (api, shared) = serve(mock).await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let pool = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    let scopes = scopes.map(str::to_string);
    db::pool::with_user_db(&pool, USER, move |c| {
        c.execute(
            "INSERT INTO google_accounts (id, email, refresh_token_enc, access_token, access_expires, scopes) VALUES (1, 'me@example.com', x'00', 'token', 9999999999, ?1)",
            [scopes],
        )
        .map_err(store::sql)?;
        Ok(())
    })
    .await
    .unwrap();
    let g = GoogleCalendar::for_tests("http://127.0.0.1:9");
    (Fixture { _tmp: tmp, pool, g, api }, shared)
}

#[tokio::test]
async fn without_the_tasks_scope_the_switch_waits_for_approval() {
    let (f, mock) = fixture(standard(), Some("openid email https://www.googleapis.com/auth/calendar")).await;
    assert!(f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap(), "needs the scope");
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert_eq!((v.enabled, v.status.as_deref()), (true, Some("needs_scope")));
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    assert!(f.all().await.is_empty() && mock.lock().unwrap().calls.is_empty(), "nothing asked of Google");
    // The grant now holds Tasks (the user approved): the next sync reads them.
    db::pool::with_user_db(&f.pool, USER, |c| c.execute("UPDATE google_accounts SET scopes = ?1", [ALL_SCOPES]).map(|_| ()).map_err(store::sql)).await.unwrap();
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    assert_eq!(f.all().await.len(), 3);
    // Google says the grant lacks the scope after all: needs_scope again, nothing removed.
    mock.lock().unwrap().no_scope = true;
    assert!(f.tasks().sync_account(&f.pool, USER, 1).await.is_err());
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert_eq!(v.status.as_deref(), Some("needs_scope"));
    assert_eq!(f.all().await.len(), 3);
}

#[tokio::test]
async fn a_tasks_api_not_enabled_in_the_cloud_project_says_so_with_its_console_link() {
    let (f, mock) = fixture(standard(), Some(ALL_SCOPES)).await;
    mock.lock().unwrap().refuse_with = Some(crate::calendar::google::api_error::DISABLED_ANSWER.to_string());
    f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap();
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    let url = "https://console.developers.google.com/apis/api/tasks.googleapis.com/overview?project=123456789012";
    assert_eq!(v.status.as_deref(), Some("error"));
    assert_eq!(v.error.as_deref(), Some(format!("Google Tasks API is not enabled in the Google Cloud project; enable it at {url}").as_str()));
    assert_eq!((v.error_code.as_deref(), v.error_detail.as_deref()), (Some("api_disabled"), Some(url)));
    // A link elsewhere is not taken: the console page is built from the project number.
    mock.lock().unwrap().refuse_with = Some(crate::calendar::google::api_error::DISABLED_ANSWER.replace("https://console.developers.google.com/", "https://phish.example/"));
    assert!(f.tasks().sync_account(&f.pool, USER, 1).await.is_err());
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert_eq!(v.error_detail.as_deref(), Some(url));
    // Other refusals: a missing scope by its reason, anything else as before.
    mock.lock().unwrap().refuse_with = Some(
        r#"{"error":{"code":403,"status":"PERMISSION_DENIED","message":"Request had insufficient authentication scopes.","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#.into(),
    );
    assert!(f.tasks().sync_account(&f.pool, USER, 1).await.is_err());
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert_eq!((v.status.as_deref(), v.error_code.as_deref()), (Some("needs_scope"), None));
    mock.lock().unwrap().refuse_with = Some(r#"{"error":{"code":403,"status":"PERMISSION_DENIED","message":"The caller does not have permission"}}"#.into());
    assert!(f.tasks().sync_account(&f.pool, USER, 1).await.is_err());
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert_eq!((v.status.as_deref(), v.error.as_deref(), v.error_code.as_deref()), (Some("error"), Some("Google task lists: refused (403)"), None));
    // Enabled at Google: the next sync clears it.
    mock.lock().unwrap().refuse_with = None;
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert_eq!((v.status.as_deref(), v.error.as_deref(), v.error_detail.as_deref()), (Some("ok"), None, None));
}

#[test]
fn the_grant_is_read_from_its_scopes() {
    assert!(has_tasks_scope(Some(ALL_SCOPES)));
    assert!(!has_tasks_scope(Some("https://www.googleapis.com/auth/tasks.readonly")));
    assert!(!has_tasks_scope(None), "accounts connected before: calendar only");
}

#[tokio::test]
async fn lists_and_tasks_are_synced_with_what_google_carries() {
    let (f, _mock) = fixture(standard(), Some(ALL_SCOPES)).await;
    assert!(!f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap());
    let ls = f.lists().await;
    let mine = ls.iter().find(|l| l.name == "My Tasks").unwrap();
    assert_eq!((mine.kind.as_str(), mine.account.as_deref()), ("google", Some("me@example.com")));
    assert!(!mine.features.priority && !mine.features.due_time && !mine.features.reminders);
    let tasks = f.all().await;
    let taxes = tasks.iter().find(|t| t.title == "File taxes").unwrap();
    assert_eq!((taxes.notes.as_str(), taxes.due.as_deref(), taxes.due_all_day), ("Before May", Some("2027-04-30"), true));
    let receipts = tasks.iter().find(|t| t.title == "Find receipts").unwrap();
    assert_eq!(receipts.parent_id.as_deref(), Some(taxes.id.as_str()), "subtasks by Google's parent");
    let coffee = tasks.iter().find(|t| t.title == "Coffee").unwrap();
    assert!(coffee.completed);
    assert_eq!(coffee.completed_at.as_deref(), Some("2027-02-01T08:00:00Z"));
}

#[tokio::test]
async fn writes_send_only_the_users_fields_and_conflicts_are_refused() {
    let (f, mock) = fixture(standard(), Some(ALL_SCOPES)).await;
    f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap();
    let b = Backends { caldav: None, google: Some(f.tasks()) };
    let taxes = f.all().await.into_iter().find(|t| t.title == "File taxes").unwrap();

    let t = update_with(&b, &f.pool, USER, &taxes.id, &Patch { completed: Some(true), ..Patch::default() }).await.unwrap();
    assert!(t.completed);
    {
        let m = mock.lock().unwrap();
        let (method, _, body) = m.calls.iter().rfind(|c| c.0 == "PATCH").unwrap();
        assert_eq!(method, "PATCH");
        assert_eq!(body, &json!({ "status": "completed" }), "only the user's field");
        assert_eq!(m.lists["L1"].1["t1"]["notes"], "Before May");
    }
    // Priority and reminders are not Google's.
    let r = update_with(&b, &f.pool, USER, &taxes.id, &Patch { priority: Some(1), ..Patch::default() }).await;
    assert!(matches!(r, Err(TaskError::Invalid(_))), "{r:?}");
    // A due time keeps its date only.
    let p = Patch { due: Some(Some(vtodo::DueInput { value: "2027-05-02T15:00".into(), all_day: false, zone: None })), ..Patch::default() };
    let t = update_with(&b, &f.pool, USER, &taxes.id, &p).await.unwrap();
    assert_eq!((t.due.as_deref(), t.due_all_day), (Some("2027-05-02"), true));

    // Changed at Google in the same field meanwhile: a conflict, Google's copy shown.
    mock.lock().unwrap().task("L1", "t1", json!({ "title": "File taxes NOW", "due": "2027-05-02T00:00:00.000Z", "status": "completed" }));
    let r = update_with(&b, &f.pool, USER, &taxes.id, &Patch { title: Some("File taxes later".into()), ..Patch::default() }).await;
    assert_eq!(r.unwrap_err(), TaskError::Conflict { fresh: None });
    assert!(f.all().await.iter().any(|t| t.title == "File taxes NOW"));
    // Changed at Google in another field: the user's change goes through.
    mock.lock().unwrap().task("L1", "t1", json!({ "title": "File taxes NOW", "notes": "Ask the accountant", "due": "2027-05-02T00:00:00.000Z", "status": "completed" }));
    let t = update_with(&b, &f.pool, USER, &taxes.id, &Patch { title: Some("File taxes later".into()), ..Patch::default() }).await.unwrap();
    assert_eq!((t.title.as_str(), t.notes.as_str()), ("File taxes later", "Ask the accountant"));
}

#[tokio::test]
async fn tasks_are_created_deleted_and_made_subtasks_at_google() {
    let (f, mock) = fixture(standard(), Some(ALL_SCOPES)).await;
    f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap();
    let b = Backends { caldav: None, google: Some(f.tasks()) };
    let list = f.lists().await.into_iter().find(|l| l.name == "Groceries").unwrap().id;
    let p = Patch {
        title: Some("Bröd".into()),
        mail: Some(Some(vtodo::MailLink { message_id: Some("<list@example.com>".into()), folder: Some("INBOX".into()), uid: Some(3) })),
        ..Patch::default()
    };
    let t = crate::tasks::create_with(&b, &f.pool, USER, list, &p).await.unwrap();
    assert_eq!(t.title, "Bröd");
    assert_eq!(t.mail.as_ref().and_then(|m| m.uid), Some(3), "the mail link is kept in Rave");
    assert!(mock.lock().unwrap().lists["L2"].1.values().any(|x| x["title"] == "Bröd"));
    // Synced again: the link stays (Google cannot carry it).
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    let again = f.all().await.into_iter().find(|x| x.title == "Bröd").unwrap();
    assert_eq!(again.mail.and_then(|m| m.message_id).as_deref(), Some("<list@example.com>"));
    // Priority refused for a Google list.
    let r = crate::tasks::create_with(&b, &f.pool, USER, list, &Patch { title: Some("x".into()), priority: Some(1), ..Patch::default() }).await;
    assert!(matches!(r, Err(TaskError::Invalid(_))));
    // A subtask: moved under its parent.
    let coffee = f.all().await.into_iter().find(|x| x.title == "Coffee").unwrap();
    let t2 = update_with(&b, &f.pool, USER, &t.id, &Patch { parent_uid: Some(Some(coffee.uid.clone())), ..Patch::default() }).await.unwrap();
    assert_eq!(t2.parent_id.as_deref(), Some(coffee.id.as_str()));
    assert!(mock.lock().unwrap().calls.iter().any(|c| c.1.ends_with("/move")));
    crate::tasks::delete_with(&b, &f.pool, USER, &t.id).await.unwrap();
    assert!(!mock.lock().unwrap().lists["L2"].1.values().any(|x| x["title"] == "Bröd"));
}

#[tokio::test]
async fn google_lists_that_go_away_switched_off_or_disconnected_stay_in_rave() {
    let (f, mock) = fixture(standard(), Some(ALL_SCOPES)).await;
    f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap();
    // Deleted at Google: kept.
    mock.lock().unwrap().lists.remove("L2");
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    let kept = f.lists().await.into_iter().find(|l| l.name == "Groceries (from me@example.com)").expect("detached");
    assert!(kept.detached && kept.kind == "local");
    assert!(f.all().await.iter().any(|t| t.title == "Coffee" && t.list_id == kept.id));
    // One list off, kept.
    let mine = db::pool::with_user_db(&f.pool, USER, |c| store::card_lists(c, "google", 1)).await.unwrap()[0].id;
    f.tasks().set_list(&f.pool, USER, 1, mine, false, true).await.unwrap();
    assert!(f.lists().await.iter().any(|l| l.name == "My Tasks (from me@example.com)"));
    // Disconnecting the account, removing its tasks from Rave: nothing deleted at Google.
    f.tasks().set_list(&f.pool, USER, 1, mine, true, true).await.unwrap();
    let before = f.all().await.len();
    db::pool::with_user_db(&f.pool, USER, |c| release(c, 1, false)).await.unwrap();
    assert_eq!(f.all().await.len(), before - 2, "only the account's own list went");
    assert!(mock.lock().unwrap().calls.iter().all(|c| c.0 != "DELETE"));
    let v = db::pool::with_user_db(&f.pool, USER, |c| view(c, 1)).await.unwrap();
    assert!(!v.enabled && v.lists.is_empty());
}

#[test]
fn hostile_google_tasks_are_cut_or_refused() {
    let t = GTask { id: "a\r\nb".into(), ..GTask::default() };
    assert!(to_todo(&t, None).is_err());
    let t = GTask { id: "ok".into(), title: Some("Ä".repeat(5000)), due: Some("2027-0Ä-01".into()), parent: Some("p\r\nX".into()), ..GTask::default() };
    let (raw, todo) = to_todo(&t, None).unwrap();
    assert_eq!(todo.title.chars().count(), vtodo::MAX_TITLE_CHARS);
    assert!(todo.due.is_none() && todo.parent_uid.is_none());
    assert!(raw.len() < vtodo::MAX_RAW_BYTES);
}

#[tokio::test]
async fn a_board_keeps_google_columns_in_rave_and_writes_done_to_google() {
    use crate::tasks::board::{self, Spot};
    let (f, mock) = fixture(standard(), Some(ALL_SCOPES)).await;
    f.tasks().set_enabled(&f.pool, USER, 1, true, true).await.unwrap();
    let b = Backends { caldav: None, google: Some(f.tasks()) };
    let taxes = f.all().await.into_iter().find(|x| x.title == "File taxes").unwrap();
    let list = taxes.list_id;
    let calls = mock.lock().unwrap().calls.len();
    // In progress: Google has no such status; nothing sent, the column kept in Rave, also over a sync.
    let v = board::move_card(&b, &f.pool, USER, &taxes.id, "doing", Spot::default()).await.unwrap();
    assert_eq!(v.cards.iter().find(|c| c.task.id == taxes.id).unwrap().column, "doing");
    assert_eq!(mock.lock().unwrap().calls.len(), calls, "nothing asked of Google");
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    let column = |v: &board::BoardView, title: &str| v.cards.iter().find(|c| c.task.title == title).unwrap().column.clone();
    let v = db::pool::with_user_db(&f.pool, USER, move |c| board::load(c, list)).await.unwrap().unwrap();
    assert_eq!(column(&v, "File taxes"), "doing");
    // Done: completed at Google, notes and due as they were.
    let v = board::move_card(&b, &f.pool, USER, &taxes.id, "done", Spot::default()).await.unwrap();
    assert_eq!(column(&v, "File taxes"), "done");
    {
        let m = mock.lock().unwrap();
        let t = &m.lists["L1"].1["t1"];
        assert_eq!((t["status"].as_str(), t["notes"].as_str(), t["due"].as_str()), (Some("completed"), Some("Before May"), Some("2027-04-30T00:00:00.000Z")));
    }
    // Reopened at Google: back in To do (the status wins over the column Rave kept).
    mock.lock().unwrap().task("L1", "t1", json!({ "title": "File taxes", "notes": "Before May", "status": "needsAction" }));
    f.tasks().sync_account(&f.pool, USER, 1).await.unwrap();
    let v = db::pool::with_user_db(&f.pool, USER, move |c| board::load(c, list)).await.unwrap().unwrap();
    assert_eq!(column(&v, "File taxes"), "todo");
}
