//! Machine-to-machine endpoints for the Iris service.
//!
//! These routes are not part of the browser API: every call must carry the
//! service token from `RAVE_INTERNAL_TOKEN`. Message reads take the workspace
//! login and password from `X-Iris-Login` / `X-Iris-Password` and log in to the
//! local Dovecot only; the customer mailbox is never touched.
//!
//! Iris (finizi-app/iris) calls these endpoints for raw `.eml` bytes and
//! attachment bytes, which MCP does not expose.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;

use crate::config::AppConfig;
use crate::imap::client::ImapClient;
use crate::imap::types::ImapCredentials;

pub fn router() -> Router {
    Router::new()
        .route("/messages/{folder}/{uid}/raw", get(raw_message))
        .route(
            "/messages/{folder}/{uid}/attachments/{index}",
            get(attachment),
        )
}

fn authorize(headers: &HeaderMap) -> Result<(), Response> {
    let Ok(expected) = std::env::var("RAVE_INTERNAL_TOKEN") else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code": "internal_disabled", "message": "RAVE_INTERNAL_TOKEN is not configured"})),
        )
            .into_response());
    };
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let Some(supplied) = supplied else {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({"code": "unauthorized"}))).into_response());
    };
    if !constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({"code": "unauthorized"}))).into_response());
    }
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn credentials(
    config: &AppConfig,
    headers: &HeaderMap,
) -> Result<ImapCredentials, Response> {
    let login = headers
        .get("x-iris-login")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let password = headers
        .get("x-iris-password")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let (Some(email), Some(password)) = (login, password) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"code": "missing_login", "message": "X-Iris-Login and X-Iris-Password are required"})),
        )
            .into_response());
    };
    let Some(host) = config.imap_host.clone() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code": "imap_not_configured"})),
        )
            .into_response());
    };
    Ok(ImapCredentials {
        host,
        port: config.imap_port,
        tls: config.tls_enabled,
        email,
        password,
    })
}

async fn raw_message(
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(imap): Extension<Arc<dyn ImapClient>>,
    Path((folder, uid)): Path<(String, u32)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return response;
    }
    let creds = match credentials(&config, &headers) {
        Ok(creds) => creds,
        Err(response) => return response,
    };
    match imap.fetch_raw_bytes(&creds, &folder, uid).await {
        Ok(payload) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "message/rfc822")
            .header(header::CONTENT_DISPOSITION, "attachment; filename=\"message.eml\"")
            .header("x-content-type-options", "nosniff")
            .body(axum::body::Body::from(payload))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(error) => upstream_error(error),
    }
}

async fn attachment(
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(imap): Extension<Arc<dyn ImapClient>>,
    Path((folder, uid, index)): Path<(String, u32, usize)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return response;
    }
    let creds = match credentials(&config, &headers) {
        Ok(creds) => creds,
        Err(response) => return response,
    };
    let want = |_: &str, _: Option<&str>, _: u64| true;
    match imap.fetch_attachments(&creds, &folder, uid, &want).await {
        Ok(attachments) => {
            let Some(part) = attachments.get(index) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"code": "attachment_not_found"})),
                )
                    .into_response();
            };
            let filename = part.filename.clone().unwrap_or_else(|| format!("attachment-{index}"));
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, part.content_type.clone())
                .header("x-filename", sanitize_filename(&filename))
                .header("x-content-type-options", "nosniff")
                .body(axum::body::Body::from(part.data.clone()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(error) => upstream_error(error),
    }
}

fn upstream_error(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"code": "upstream", "message": error.to_string()})),
    )
        .into_response()
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '"' | '\\' | '\r' | '\n'))
        .take(200)
        .collect()
}
