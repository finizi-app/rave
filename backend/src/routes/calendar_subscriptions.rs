//! Calendar subscriptions (see `crate::calendar::subscriptions`).
//!
//! - `GET    /api/calendar/subscriptions`              the list (`available`: the feature is on)
//! - `POST   /api/calendar/subscriptions`              add: `url` (https, or `webcal://`), `name`, `color`,
//!   `refresh_minutes`, `reminder_minutes`; fetched in the background at once
//! - `PUT    /api/calendar/subscriptions/{id}`         change any of those, or `visible`
//! - `DELETE /api/calendar/subscriptions/{id}`         remove (nothing changes at the source)
//! - `POST   /api/calendar/subscriptions/{id}/refresh` fetch now (at most once a minute)
//!
//! The URL is never sent back; `host` stands for it.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Deserializer};

use crate::auth::session::SessionState;
use crate::calendar::subscriptions::{self, api_codes, Changes, Subscriptions};
use crate::db;
use crate::error::AppError;

fn service() -> Result<&'static Arc<Subscriptions>, AppError> {
    subscriptions::global().ok_or_else(|| {
        AppError::ServiceUnavailable("Calendar subscriptions are not available on this server".to_string()).with_code(api_codes::UNAVAILABLE)
    })
}

/// Missing: unchanged; `null`: none; a number: that.
fn double_option<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<i64>>, D::Error> {
    Option::<i64>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
pub struct Body {
    url: Option<String>,
    name: Option<String>,
    color: Option<String>,
    visible: Option<bool>,
    refresh_minutes: Option<i64>,
    #[serde(default, deserialize_with = "double_option")]
    reminder_minutes: Option<Option<i64>>,
}

fn invalid(field: &'static str) -> AppError {
    AppError::BadRequest(format!("Invalid {field}")).with_code(crate::error::codes::INVALID_SETTING).with_detail(field)
}

fn url_refused(fail: crate::calendar::http::FetchFail) -> AppError {
    AppError::BadRequest("This address cannot be subscribed to".to_string()).with_code(api_codes::URL).with_detail(fail.code)
}

/// The body as changes: values checked, the name trimmed and cut.
fn changes(b: Body) -> Result<(Changes, Option<String>), AppError> {
    let name = b.name.map(|n| n.trim().chars().take(subscriptions::MAX_NAME_CHARS).collect::<String>());
    let c = Changes {
        name: name.filter(|n| !n.is_empty()),
        color: b.color,
        visible: b.visible,
        refresh_minutes: b.refresh_minutes,
        reminder_minutes: b.reminder_minutes,
    };
    subscriptions::check_changes(&c).map_err(invalid)?;
    Ok((c, b.url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty())))
}

async fn view(pool: &db::pool::DbPoolManager, svc: &Subscriptions, user: &str, id: i64) -> Result<Response, AppError> {
    let v = db::pool::with_user_db(pool, user, move |c| subscriptions::get(c, id))
        .await
        .map_err(AppError::InternalError)?
        .ok_or_else(|| AppError::NotFound("No such subscription".to_string()))?;
    Ok(Json(subscriptions::SubscriptionView { refreshing: svc.is_refreshing(user, id), ..v }).into_response())
}

pub async fn list(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let Some(svc) = subscriptions::global() else {
        return Ok(Json(serde_json::json!({ "available": false, "subscriptions": [] })).into_response());
    };
    let list = db::pool::with_user_db(&pool, &session.user_hash, subscriptions::list).await.map_err(AppError::InternalError)?;
    let list: Vec<_> = list
        .into_iter()
        .map(|v| {
            let refreshing = svc.is_refreshing(&session.user_hash, v.id);
            subscriptions::SubscriptionView { refreshing, ..v }
        })
        .collect();
    Ok(Json(serde_json::json!({
        "available": true,
        "subscriptions": list,
        "refresh_choices": subscriptions::REFRESH_CHOICES,
        "default_refresh_minutes": subscriptions::DEFAULT_REFRESH_MINUTES,
    }))
    .into_response())
}

pub async fn create(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<Body>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let (c, url) = changes(body)?;
    let url = url.ok_or_else(|| invalid("url"))?;
    let (url, host) = svc.check_url(&url).map_err(url_refused)?;
    let name = c.name.clone().unwrap_or_else(|| host.clone());
    let user = session.user_hash.clone();
    let sealer = {
        let svc = Arc::clone(svc);
        let user = user.clone();
        move |id: i64| svc.seal(&user, id, &url)
    };
    let id = db::pool::with_user_db(&pool, &user, move |conn| subscriptions::insert(conn, &name, &host, &c, sealer))
        .await
        .map_err(|e| {
            if e == api_codes::LIMIT {
                AppError::Status { status: StatusCode::FORBIDDEN, code: api_codes::LIMIT, message: "Too many subscriptions".to_string() }
            } else {
                AppError::InternalError(e)
            }
        })?;
    svc.user_changed(&user).await;
    let resp = view(&pool, svc, &user, id).await?;
    Ok((StatusCode::CREATED, resp).into_response())
}

pub async fn update(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(body): Json<Body>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let (c, url) = changes(body)?;
    let new_url = match url {
        Some(u) => {
            let (url, host) = svc.check_url(&u).map_err(url_refused)?;
            Some((svc.seal(&session.user_hash, id, &url), host))
        }
        None => None,
    };
    let refetch = new_url.is_some() || c.refresh_minutes.is_some();
    let found = db::pool::with_user_db(&pool, &session.user_hash, move |conn| subscriptions::update(conn, id, &c, new_url))
        .await
        .map_err(AppError::InternalError)?;
    if !found {
        return Err(AppError::NotFound("No such subscription".to_string()));
    }
    if refetch {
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
    let deleted = db::pool::with_user_db(&pool, &session.user_hash, move |conn| subscriptions::delete(conn, id))
        .await
        .map_err(AppError::InternalError)?;
    if !deleted {
        return Err(AppError::NotFound("No such subscription".to_string()));
    }
    Ok(Json(serde_json::json!({ "status": "deleted" })).into_response())
}

pub async fn refresh(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let svc = service()?;
    let exists = db::pool::with_user_db(&pool, &session.user_hash, move |conn| subscriptions::get(conn, id))
        .await
        .map_err(AppError::InternalError)?
        .is_some();
    if !exists {
        return Err(AppError::NotFound("No such subscription".to_string()));
    }
    if svc.refresh_now(&session.user_hash, id).await.is_err() {
        return Err(AppError::Status {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: api_codes::BUSY,
            message: "Refreshed a moment ago; try again in a minute".to_string(),
        });
    }
    // The outcome (updated, or the error in words) is in the subscription's status.
    view(&pool, svc, &session.user_hash, id).await
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, post, put};

    Routes::new()
        .route(
            "/calendar/subscriptions",
            get(list).post(create),
        )
        .demo_hidden()
        .route(
            "/calendar/subscriptions/{id}",
            put(update).delete(remove),
        )
        .demo_hidden()
        .route("/calendar/subscriptions/{id}/refresh", post(refresh))
        .demo_hidden()
        .authed()
}
