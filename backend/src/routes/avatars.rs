//! Sender images (see `crate::avatars`).
//!
//! - `GET /api/avatars?emails=a@x,b@y` (at most [`MAX_BATCH`]): for each
//!   address the image's path under `/api` (`/avatars/img/<key>?v=<version>`)
//!   or null, and `later`: the addresses not looked up now (the server is
//!   busy or the user's lookups for the hour are used up; nothing is
//!   remembered, so the browser asks again on a later view). Looked up now
//!   when not cached, a few at a time, through the registrable domain only
//!   (`avatars::When::Display`).
//! - `GET /api/avatars/img/{key}`: the cached image, for the signed-in user
//!   only, with the type it was checked to be, `nosniff` and a sandboxing
//!   Content-Security-Policy (SVG logos run nothing even when opened directly).
//!
//! Both need a session (the browser's `<img>` sends the cookie and the
//! account in the query). Refused in the demo (`crate::demo`), and off with
//! AVATARS_ENABLED=false: then every address answers null.

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::StreamExt;
use serde::Deserialize;

use crate::auth::session::SessionState;
use crate::avatars::{self, Answer, Sources, When};
use crate::db;
use crate::error::AppError;

/// Most addresses in one request.
pub const MAX_BATCH: usize = 50;
/// Addresses of one request looked up at the same time.
const PER_REQUEST: usize = 4;

#[derive(Deserialize)]
pub struct AvatarQuery {
    #[serde(default)]
    emails: String,
}

/// `GET /api/avatars?emails=...`
pub async fn lookup(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Query(q): Query<AvatarQuery>,
) -> Result<Response, AppError> {
    let emails: Vec<String> = q.emails.split(',').map(str::trim).filter(|e| !e.is_empty()).map(String::from).collect();
    if emails.len() > MAX_BATCH {
        return Err(AppError::BadRequest(format!("At most {MAX_BATCH} addresses")));
    }
    let mut out = serde_json::Map::new();
    for e in &emails {
        out.insert(e.clone(), serde_json::Value::Null);
    }
    let service = avatars::global();
    let sources = match service {
        Some(_) => Sources::from_list(
            &db::pool::with_user_db(&db_pool_manager, &session.user_hash, db::display_preferences::sender_images)
                .await
                .map_err(AppError::InternalError)?,
        ),
        None => Sources::default(),
    };
    let mut later = Vec::new();
    if let Some(service) = service.filter(|_| sources.any()) {
        let user_hash = session.user_hash.clone();
        let found: Vec<(String, Answer)> = futures::stream::iter(emails)
            .map(|asked| {
                let user_hash = user_hash.clone();
                async move {
                    let answer = match avatars::normalize_email(&asked) {
                        Some(email) => service.lookup(&user_hash, &email, sources, When::Display).await,
                        None => Answer::Nothing,
                    };
                    (asked, answer)
                }
            })
            .buffer_unordered(PER_REQUEST)
            .collect()
            .await;
        for (asked, answer) in found {
            match answer {
                Answer::Image { key, version } => {
                    out.insert(asked, serde_json::Value::String(format!("/avatars/img/{key}?v={version}")));
                }
                Answer::Later => later.push(asked),
                Answer::Nothing => {}
            }
        }
    }
    let mut res = Json(serde_json::json!({ "avatars": out, "later": later })).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(res)
}

/// `GET /api/avatars/img/{key}`
pub async fn image(Extension(session): Extension<SessionState>, Path(key): Path<String>) -> Response {
    let Some(service) = avatars::global() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some((bytes, content_type)) = service.image(&session.user_hash, &key).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut res = Response::new(axum::body::Body::from(bytes));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    // The URL carries the version (`v`), so the browser may keep it.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=2592000, immutable"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    res
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::get;

    Routes::new()
        .route("/avatars", get(lookup))
        .demo_hidden()
        .route("/avatars/img/{key}", get(image))
        .demo_hidden()
        .authed()
}
