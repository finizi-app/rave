//! My account → Mailbox: "Your mailbox was exported by an administrator on
//! …", until the user dismisses it. An administrator cannot read anyone's
//! mail in Rave; an export is the one way out, so the user is told
//! (Administration → Users → Export records it, `routes::admin`).

use axum::Extension;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::auth::session::SessionState;
use crate::db::server;
use crate::routes::AppServices;
use crate::routes::auth::json_error;

/// `GET /api/account/export-notice`: `{"exportedAt": <unix seconds> | null}`.
pub async fn get_notice(Extension(session): Extension<SessionState>, services: AppServices) -> Response {
    let login = session.email.clone();
    match server::with_server_db(&services.server_db, move |c| server::export_notice(c, &login)).await {
        Ok(at) => (StatusCode::OK, Json(serde_json::json!({ "exportedAt": at }))).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "Could not read the export notice");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred")
        }
    }
}

/// `POST /api/account/export-notice/dismiss`: the user has seen it.
pub async fn dismiss_notice(Extension(session): Extension<SessionState>, services: AppServices) -> Response {
    let login = session.email.clone();
    match server::with_server_db(&services.server_db, move |c| server::dismiss_export_notice(c, &login)).await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "status": "dismissed" }))).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "Could not dismiss the export notice");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred")
        }
    }
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::{get, post};

    Routes::new()
        .route("/account/export-notice", get(get_notice))
        .route("/account/export-notice/dismiss", post(dismiss_notice))
        .demo(Method::POST, Demo::Write)
        .authed()
}
