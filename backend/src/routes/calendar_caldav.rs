//! CalDAV accounts (see `crate::calendar::caldav_accounts`); their events are changed through the event routes (`routes::calendar`).
//!
//! - `GET    /api/calendar/caldav`                       the accounts and their calendars (`available`: the feature is on)
//! - `POST   /api/calendar/caldav`                       add: `url`, `username`, `password`, `name`, `preset`,
//!   `refresh_minutes`; the calendars are found first, nothing is saved if that fails
//! - `POST   /api/calendar/caldav/probe`                 `email` → where its server may be (`url`, `how`), found without credentials
//! - `PUT    /api/calendar/caldav/{id}`                  `name`, `refresh_minutes`, or a new `password` (with `username`)
//! - `DELETE /api/calendar/caldav/{id}?tasks=keep|remove` remove (nothing changes on the server; its tasks
//!   stay in Rave as lists of its own unless `tasks=remove`)
//! - `PUT    /api/calendar/caldav/{id}/tasks`            Tasks on or off: `enabled`, `keep`
//! - `PUT    /api/calendar/caldav/{id}/task-lists/{list}` one task list on or off: `enabled`, `keep`
//! - `POST   /api/calendar/caldav/{id}/refresh`          sync now (at most once a minute)
//! - `PUT    /api/calendar/caldav/{id}/calendars/{cal}`  `visible`, `color`, `reminder_minutes`
//!
//! The URL and password are never sent back; `host` and `username` stand for them.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Deserializer};

use crate::auth::session::SessionState;
use crate::calendar::caldav_accounts::{self as accounts, api_codes, AccountChanges, AddError, AddInput, CalDavAccounts, CalendarChanges};
use crate::db;
use crate::error::AppError;

fn service() -> Result<&'static Arc<CalDavAccounts>, AppError> {
    accounts::global()
        .ok_or_else(|| AppError::ServiceUnavailable("CalDAV accounts are not available on this server".to_string()).with_code(api_codes::UNAVAILABLE))
}

fn double_option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<i64>>, D::Error> {
    Option::<i64>::deserialize(d).map(Some)
}

fn invalid(field: &'static str) -> AppError {
    AppError::BadRequest(format!("Invalid {field}")).with_code(crate::error::codes::INVALID_SETTING).with_detail(field)
}

fn not_found() -> AppError {
    AppError::NotFound("No such calendar account".to_string())
}

fn clean_name(n: Option<String>) -> Option<String> {
    n.map(|n| n.trim().chars().take(accounts::MAX_NAME_CHARS).collect::<String>()).filter(|n| !n.is_empty())
}

#[derive(Deserialize)]
pub struct AddBody {
    url: String,
    username: String,
    password: String,
    name: Option<String>,
    preset: Option<String>,
    refresh_minutes: Option<i64>,
    /// Sync its calendars (default) and/or its address books.
    #[serde(default = "yes")]
    calendars: bool,
    #[serde(default)]
    contacts: bool,
    /// Also sync its task lists (switched on after the account is added).
    #[serde(default)]
    tasks: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
pub struct UpdateBody {
    name: Option<String>,
    refresh_minutes: Option<i64>,
    username: Option<String>,
    password: Option<String>,
}

#[derive(Deserialize)]
pub struct CalendarBody {
    color: Option<String>,
    visible: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    reminder_minutes: Option<Option<i64>>,
}

#[derive(Deserialize)]
pub struct ProbeBody {
    email: String,
}

const PRESETS: [&str; 5] = ["icloud", "fastmail", "nextcloud", "radicale", "other"];

async fn view(pool: &db::pool::DbPoolManager, svc: &CalDavAccounts, user: &str, id: i64) -> Result<Response, AppError> {
    let v = db::pool::with_user_db(pool, user, move |c| accounts::get(c, id)).await.map_err(AppError::InternalError)?.ok_or_else(not_found)?;
    Ok(Json(accounts::AccountView { refreshing: svc.is_refreshing(user, id), ..v }).into_response())
}

pub async fn list(Extension(session): Extension<SessionState>, Extension(pool): Extension<Arc<db::pool::DbPoolManager>>) -> Result<Response, AppError> {
    let Some(svc) = accounts::global() else {
        return Ok(Json(serde_json::json!({ "available": false, "accounts": [] })).into_response());
    };
    let list = db::pool::with_user_db(&pool, &session.user_hash, accounts::list).await.map_err(AppError::InternalError)?;
    let list: Vec<_> = list
        .into_iter()
        .map(|v| {
            let refreshing = svc.is_refreshing(&session.user_hash, v.id);
            accounts::AccountView { refreshing, ..v }
        })
        .collect();
    Ok(Json(serde_json::json!({
        "available": true,
        "accounts": list,
        "refresh_choices": accounts::REFRESH_CHOICES,
        "default_refresh_minutes": accounts::DEFAULT_REFRESH_MINUTES,
    }))
    .into_response())
}

pub async fn create(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<AddBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    accounts::check_credentials(&body.username, &body.password).map_err(invalid)?;
    accounts::check_refresh(body.refresh_minutes).map_err(invalid)?;
    if !body.calendars && !body.contacts {
        return Err(invalid("calendars"));
    }
    if body.preset.as_deref().is_some_and(|p| !PRESETS.contains(&p)) {
        return Err(invalid("preset"));
    }
    let input = AddInput {
        url: body.url.trim().to_string(),
        username: body.username.trim().to_string(),
        password: body.password,
        name: clean_name(body.name),
        preset: body.preset,
        refresh_minutes: body.refresh_minutes,
        calendars: body.calendars,
        contacts: body.contacts,
    };
    let user = session.user_hash.clone();
    let id = svc.add(&user, input).await.map_err(|e| match e {
        AddError::Discovery(f) => AppError::BadRequest("The calendar account could not be added".to_string())
            .with_code(api_codes::DISCOVERY)
            .with_detail(f.code),
        AddError::Limit => AppError::Status { status: StatusCode::FORBIDDEN, code: api_codes::LIMIT, message: "Too many calendar sources".to_string() },
        AddError::Internal(e) => AppError::InternalError(e),
    })?;
    if body.tasks {
        // An account without task lists is added all the same, Tasks off.
        if let Err(e) = svc.set_tasks(&user, id, true, true).await {
            tracing::debug!(account = id, error = ?e, "Tasks not turned on for a new account");
        }
    }
    svc.user_changed(&user).await;
    let resp = view(&pool, svc, &user, id).await?;
    Ok((StatusCode::CREATED, resp).into_response())
}

pub async fn probe(Json(body): Json<ProbeBody>) -> Result<Response, AppError> {
    let svc = service()?;
    if body.email.len() > 320 {
        return Err(invalid("email"));
    }
    let found = svc.probe(&body.email).await;
    Ok(Json(serde_json::json!({
        "url": found.as_ref().map(|f| f.0.clone()),
        "how": found.map(|f| f.1),
    }))
    .into_response())
}

pub async fn update(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(body): Json<UpdateBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    accounts::check_refresh(body.refresh_minutes).map_err(invalid)?;
    let changes = AccountChanges { name: clean_name(body.name), refresh_minutes: body.refresh_minutes };
    let user = session.user_hash.clone();
    let found = db::pool::with_user_db(&pool, &user, move |c| accounts::update(c, id, &changes)).await.map_err(AppError::InternalError)?;
    if !found {
        return Err(not_found());
    }
    if let Some(password) = body.password {
        let current = db::pool::with_user_db(&pool, &user, move |c| accounts::get(c, id)).await.map_err(AppError::InternalError)?.ok_or_else(not_found)?;
        let login = body.username.map(|u| u.trim().to_string()).unwrap_or(current.username);
        accounts::check_credentials(&login, &password).map_err(invalid)?;
        let sealed = svc.seal_password(&user, id, &password);
        db::pool::with_user_db(&pool, &user, move |c| accounts::set_credentials(c, id, &login, &sealed)).await.map_err(AppError::InternalError)?;
    }
    svc.user_changed(&user).await;
    view(&pool, svc, &user, id).await
}

pub async fn update_calendar(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path((id, cal)): Path<(i64, i64)>,
    Json(body): Json<CalendarBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let changes = CalendarChanges { color: body.color, visible: body.visible, reminder_minutes: body.reminder_minutes };
    accounts::check_calendar_changes(&changes).map_err(invalid)?;
    let shown = changes.visible == Some(true);
    let found = db::pool::with_user_db(&pool, &session.user_hash, move |c| accounts::update_calendar(c, id, cal, &changes))
        .await
        .map_err(AppError::InternalError)?;
    if !found {
        return Err(not_found());
    }
    if shown {
        svc.user_changed(&session.user_hash).await;
    }
    view(&pool, svc, &session.user_hash, id).await
}

#[derive(Deserialize)]
pub struct RemoveQuery {
    /// "keep" (default): its task lists stay in Rave as lists of its own;
    /// "remove": forgotten in Rave (they stay on the server).
    tasks: Option<String>,
}

pub async fn remove(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    axum::extract::Query(q): axum::extract::Query<RemoveQuery>,
) -> Result<Response, AppError> {
    service()?;
    let keep = match q.tasks.as_deref() {
        None | Some("keep") => true,
        Some("remove") => false,
        Some(_) => return Err(invalid("tasks")),
    };
    let deleted = db::pool::with_user_db(&pool, &session.user_hash, move |c| accounts::delete_keeping_tasks(c, id, keep)).await.map_err(AppError::InternalError)?;
    if !deleted {
        return Err(not_found());
    }
    Ok(Json(serde_json::json!({ "status": "deleted" })).into_response())
}

pub async fn refresh(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let exists = db::pool::with_user_db(&pool, &session.user_hash, move |c| accounts::get(c, id)).await.map_err(AppError::InternalError)?.is_some();
    if !exists {
        return Err(not_found());
    }
    if svc.refresh_now(&session.user_hash, id).await.is_err() {
        return Err(AppError::Status {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: api_codes::BUSY,
            message: "Synced a moment ago; try again in a minute".to_string(),
        });
    }
    view(&pool, svc, &session.user_hash, id).await
}

#[derive(Deserialize)]
pub struct SwitchBody {
    pub enabled: bool,
    /// Tasks and task lists switched off: keep their tasks in Rave as lists
    /// of its own (default) or forget them in Rave.
    #[serde(default = "yes")]
    pub keep: bool,
}

fn switch_refusal(e: crate::calendar::caldav_accounts::contacts::EnableError) -> AppError {
    use crate::calendar::caldav_accounts::contacts::EnableError;
    match e {
        EnableError::NotFound => not_found(),
        EnableError::NeedsAuth => AppError::Status {
            status: StatusCode::CONFLICT,
            code: api_codes::NEEDS_AUTH,
            message: "Enter the account's password again first".to_string(),
        },
        EnableError::LastService => AppError::BadRequest("Calendars or contacts stay on; remove the account to stop both".to_string())
            .with_code(api_codes::LAST_SERVICE),
        EnableError::Discovery(f) => AppError::BadRequest("Nothing was found for this account".to_string()).with_code(api_codes::CONTACTS).with_detail(f.code),
        EnableError::Internal(e) => AppError::InternalError(e),
    }
}

/// `PUT /api/calendar/caldav/{id}/contacts {enabled}`: the account's address
/// books on (found first; an error when there are none) or off (its contacts
/// forgotten in Rave, nothing changed on the server).
pub async fn set_contacts(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(body): Json<SwitchBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let user = session.user_hash.clone();
    svc.set_contacts(&user, id, body.enabled).await.map_err(switch_refusal)?;
    svc.user_changed(&user).await;
    view(&pool, svc, &user, id).await
}

/// `PUT /api/calendar/caldav/{id}/books/{book} {enabled}`: one address book
/// on (synced now) or off (its contacts forgotten in Rave, nothing changed on
/// the server).
pub async fn set_book(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path((id, book)): Path<(i64, i64)>,
    Json(body): Json<SwitchBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let user = session.user_hash.clone();
    let on = body.enabled;
    let found = db::pool::with_user_db(&pool, &user, move |c| crate::contacts::address_books::set_book(c, id, book, on))
        .await
        .map_err(|e| AppError::InternalError(format!("Database error: {e}")))?;
    if !found {
        return Err(AppError::NotFound("No such address book".to_string()));
    }
    svc.user_changed(&user).await;
    view(&pool, svc, &user, id).await
}

/// `PUT /api/calendar/caldav/{id}/calendars {enabled}`: the account's
/// calendars on (found first) or off (forgotten in Rave, nothing changed on
/// the server). Contacts or calendars stay on.
pub async fn set_calendars(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(body): Json<SwitchBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let user = session.user_hash.clone();
    svc.set_calendars(&user, id, body.enabled).await.map_err(|e| match e {
        crate::calendar::caldav_accounts::contacts::EnableError::Discovery(f) => AppError::BadRequest("No calendars were found for this account".to_string())
            .with_code(api_codes::DISCOVERY)
            .with_detail(f.code),
        other => switch_refusal(other),
    })?;
    svc.user_changed(&user).await;
    view(&pool, svc, &user, id).await
}

/// `PUT /api/calendar/caldav/{id}/tasks {enabled, keep}`: the account's task
/// lists on (found first; an error when there are none) or off (kept in Rave
/// as lists of its own unless `keep` is false; nothing changed on the server).
pub async fn set_tasks(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(body): Json<SwitchBody>,
) -> Result<Response, AppError> {
    use crate::calendar::caldav_accounts::contacts::EnableError;
    let svc = service()?;
    let user = session.user_hash.clone();
    svc.set_tasks(&user, id, body.enabled, body.keep).await.map_err(|e| match e {
        EnableError::Discovery(f) => AppError::BadRequest("No task lists were found for this account".to_string())
            .with_code(crate::routes::tasks::codes::DISCOVERY)
            .with_detail(f.code),
        other => switch_refusal(other),
    })?;
    svc.user_changed(&user).await;
    view(&pool, svc, &user, id).await
}

/// `PUT /api/calendar/caldav/{id}/task-lists/{list} {enabled, keep}`: one
/// task list on (synced now) or off (kept in Rave unless `keep` is false).
pub async fn set_task_list(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path((id, list)): Path<(i64, i64)>,
    Json(body): Json<SwitchBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let user = session.user_hash.clone();
    let found = svc.set_task_list(&user, id, list, body.enabled, body.keep).await.map_err(|e| AppError::InternalError(format!("Database error: {e}")))?;
    if !found {
        return Err(AppError::NotFound("No such task list".to_string()));
    }
    svc.user_changed(&user).await;
    view(&pool, svc, &user, id).await
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, post, put};

    Routes::new()
        .route("/calendar/caldav", get(list).post(create))
        .demo_hidden()
        .route("/calendar/caldav/probe", post(probe))
        .demo_hidden()
        .route("/calendar/caldav/{id}", put(update).delete(remove))
        .demo_hidden()
        .route("/calendar/caldav/{id}/refresh", post(refresh))
        .demo_hidden()
        .route("/calendar/caldav/{id}/contacts", put(set_contacts))
        .demo_hidden()
        .route("/calendar/caldav/{id}/books/{book}", put(set_book))
        .demo_hidden()
        .route("/calendar/caldav/{id}/calendars", put(set_calendars))
        .demo_hidden()
        .route("/calendar/caldav/{id}/tasks", put(set_tasks))
        .demo_hidden()
        .route("/calendar/caldav/{id}/task-lists/{list}", put(set_task_list))
        .demo_hidden()
        .route("/calendar/caldav/{id}/calendars/{cal}", put(update_calendar))
        .demo_hidden()
        .authed()
}
