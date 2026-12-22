//! Settings → Reading → Remote images (see `crate::remote_images`).
//!
//! - `GET /api/settings/remote-images`: the choice, the allow list and
//!   whether the server has the image proxy.
//! - `PUT /api/settings/remote-images`: `{ "mode"?: ..., "senders"?: [...] }`,
//!   the allow list replaced as a whole (that is how entries are removed).
//! - `POST /api/settings/remote-images/senders`: `{ "entry": "anna@example.com" }`
//!   adds one ("Always show images from this sender").
//!
//! Addresses and domains are checked; a bad one is a 400 `INVALID_SETTING`
//! with the detail `remote_image_senders`, and nothing is stored.

use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;
use crate::remote_images::{self, Mode};

/// The setting as the settings page shows it.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct RemoteImagesSettings {
    /// The user's choice, or the default for this server.
    pub mode: Mode,
    /// Whether the server has the image proxy (`IMAGE_PROXY_ENABLED`):
    /// without it "proxy" blocks too, and is not offered.
    pub proxy_available: bool,
    /// Allowed addresses and domains (`@example.com`), lower case, sorted.
    pub senders: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct UpdateRemoteImages {
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub mode: Option<Mode>,
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub senders: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct AddRemoteImageSender {
    /// An address, or a whole domain as `@example.com`.
    pub entry: String,
}

fn proxy_on() -> bool {
    crate::image_proxy::global().is_some()
}

fn read(
    conn: &rusqlite::Connection,
    proxy_available: bool,
) -> Result<RemoteImagesSettings, String> {
    Ok(RemoteImagesSettings {
        mode: remote_images::mode(conn, proxy_available)?,
        proxy_available,
        senders: remote_images::senders(conn)?,
    })
}

fn map_error(message: String) -> AppError {
    if message.starts_with("Invalid ") {
        AppError::BadRequest(message)
            .with_code(crate::error::codes::INVALID_SETTING)
            .with_detail("remote_image_senders".to_string())
    } else {
        AppError::InternalError(message)
    }
}

/// `GET /api/settings/remote-images`
pub async fn get_settings(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let proxy = proxy_on();
    let settings = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        read(conn, proxy)
    })
    .await
    .map_err(AppError::InternalError)?;
    Ok(Json(settings).into_response())
}

/// `PUT /api/settings/remote-images`
pub async fn update_settings(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<UpdateRemoteImages>,
) -> Result<Response, AppError> {
    let proxy = proxy_on();
    let settings = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        // The list first: a bad entry leaves the choice alone too.
        if let Some(list) = &body.senders {
            remote_images::set_senders(conn, list)?;
        }
        if let Some(mode) = body.mode {
            remote_images::set_mode(conn, mode)?;
        }
        read(conn, proxy)
    })
    .await
    .map_err(map_error)?;
    Ok(Json(settings).into_response())
}

/// `POST /api/settings/remote-images/senders`
pub async fn add_sender(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<AddRemoteImageSender>,
) -> Result<Response, AppError> {
    let proxy = proxy_on();
    let settings = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        remote_images::add_sender(conn, &body.entry)?;
        read(conn, proxy)
    })
    .await
    .map_err(map_error)?;
    Ok(Json(settings).into_response())
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, post};

    Routes::new()
        .route(
            "/settings/remote-images",
            get(get_settings).put(update_settings),
        )
        .route("/settings/remote-images/senders", post(add_sender))
        .authed()
}
