//! People in chats linked to the user's contacts (feature `matrix`;
//! [`crate::db::chat_links`], [`crate::matrix::names`]):
//!
//! - `GET /api/chat/links` → `{links: [{user_id, contact_id, name, email}]}`:
//!   every link whose contact still exists; `name` is what chat shows.
//! - `PUT /api/chat/links` `{user_id, contact_id}`: link the person (their
//!   Matrix ID) to the contact, replacing an earlier link; `contact_id: null`
//!   removes the link. → `{links: [...]}` as `GET`. 400 for a malformed
//!   Matrix ID, 404 for an unknown contact.
//!
//! The names change at once in what the server sends next (chat list,
//! timeline, live events, push, search); the web app reloads its chat lists.

use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkBody {
    pub user_id: String,
    pub contact_id: Option<String>,
}

async fn links_json(pool: &Arc<db::pool::DbPoolManager>, user: &str) -> Result<Response, AppError> {
    let links = db::pool::with_user_db(pool, user, db::chat_links::list).await.map_err(AppError::InternalError)?;
    Ok(Json(json!({ "links": links })).into_response())
}

/// `GET /api/chat/links`.
pub async fn list(Extension(session): Extension<SessionState>, Extension(pool): Extension<Arc<db::pool::DbPoolManager>>) -> Result<Response, AppError> {
    links_json(&pool, &session.user_hash).await
}

/// `PUT /api/chat/links`.
pub async fn set(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(b): Json<LinkBody>,
) -> Result<Response, AppError> {
    let user_id = b.user_id.trim().to_string();
    if !db::chat_links::is_user_id(&user_id) {
        return Err(AppError::BadRequest("not a Matrix user ID".to_string()));
    }
    let user = session.user_hash.clone();
    match b.contact_id.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()) {
        Some(contact) => {
            let now = chrono::Utc::now().timestamp();
            let uid = user_id.clone();
            let found = db::pool::with_user_db(&pool, &user, move |c| db::chat_links::set(c, &uid, &contact, now))
                .await
                .map_err(AppError::InternalError)?;
            if !found {
                return Err(AppError::NotFound("No such contact".to_string()));
            }
        }
        None => {
            let uid = user_id.clone();
            db::pool::with_user_db(&pool, &user, move |c| db::chat_links::remove(c, &uid)).await.map_err(AppError::InternalError)?;
        }
    }
    if let Some(m) = crate::matrix::global() {
        for c in m.all(&user).await {
            c.meta.forget_names().await;
        }
    }
    links_json(&pool, &user).await
}

/// This module's routes (`routes::registry`): signed in, with CSRF; slow ones logged (`matrix::timing`).
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::get;

    Routes::new()
        // The demo may name a chat person after a contact (its own contacts).
        .route("/chat/links", get(list).put(set))
        .demo_capped(Method::PUT, Demo::Write, "chat_contact_links", 100)
        // Slow requests opening a room, with where the time went (#101).
        .layer(axum::middleware::from_fn(crate::matrix::timing::slow_requests))
        .authed()
}
