//! Outlook.com / Microsoft 365 calendars of Microsoft connected accounts
//! (see `crate::calendar::graph_accounts`). Turning Calendar on is a sign-in
//! (`POST /api/fetch-accounts/oauth/microsoft/start` with `calendar: true`
//! and the account's address as `login_hint`); the events are changed
//! through the event routes (`routes::calendar`).
//!
//! - `GET    /api/calendar/microsoft`                       the accounts' calendar sources (`available`: the feature is on)
//! - `PUT    /api/calendar/microsoft/{id}/calendars/{cal}`  `visible`, `color`
//! - `POST   /api/calendar/microsoft/{id}/refresh`          sync now (at most once a minute)
//! - `DELETE /api/calendar/microsoft/{id}`                  Calendar off (nothing changes at Microsoft)

use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use crate::auth::session::SessionState;
use crate::calendar::graph_accounts::{self as accounts, api_codes, GraphAccounts};
use crate::db;
use crate::error::AppError;

fn service() -> Result<&'static Arc<GraphAccounts>, AppError> {
    accounts::global().ok_or_else(|| {
        AppError::ServiceUnavailable("Microsoft calendars are not available on this server".to_string()).with_code(api_codes::UNAVAILABLE)
    })
}

fn not_found() -> AppError {
    AppError::NotFound("No such calendar account".to_string())
}

#[derive(Deserialize)]
pub struct CalendarBody {
    color: Option<String>,
    visible: Option<bool>,
}

async fn view(pool: &db::pool::DbPoolManager, svc: &GraphAccounts, user: &str, id: i64) -> Result<Response, AppError> {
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
    Ok(Json(serde_json::json!({ "available": true, "accounts": list })).into_response())
}

pub async fn update_calendar(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path((id, cal)): Path<(i64, i64)>,
    Json(body): Json<CalendarBody>,
) -> Result<Response, AppError> {
    let svc = service()?;
    if body.color.as_deref().is_some_and(|c| !crate::calendar::store::PALETTE.iter().any(|(n, _)| *n == c)) {
        return Err(AppError::BadRequest("Invalid color".to_string()).with_code(crate::error::codes::INVALID_SETTING).with_detail("color"));
    }
    let shown = body.visible == Some(true);
    let found = db::pool::with_user_db(&pool, &session.user_hash, move |c| accounts::update_calendar(c, id, cal, body.visible, body.color.as_deref()))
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

pub async fn remove(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    service()?;
    let deleted = db::pool::with_user_db(&pool, &session.user_hash, move |c| accounts::delete(c, id)).await.map_err(AppError::InternalError)?;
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

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, post, put, delete};

    Routes::new()
        .route("/calendar/microsoft", get(list))
        .route("/calendar/microsoft/{id}", delete(remove))
        .route("/calendar/microsoft/{id}/refresh", post(refresh))
        .route("/calendar/microsoft/{id}/calendars/{cal}", put(update_calendar))
        .authed()
}
