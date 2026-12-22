//! Web Push subscriptions: `GET /api/push/key`, `POST /api/push/subscribe`,
//! `POST /api/push/unsubscribe`. See [`crate::web_push`].
//! Devices running the Android app: `POST /api/push/native`,
//! `DELETE /api/push/native/{device_id}`. See [`crate::native_push`].

use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use crate::auth::session::SessionState;
use crate::error::AppError;
use crate::web_push::{self, Subscription};

fn service() -> Result<&'static std::sync::Arc<web_push::WebPush>, AppError> {
    web_push::global().ok_or_else(|| AppError::ServiceUnavailable("Web Push is not set up".to_string()))
}

/// The server's VAPID public key, for `pushManager.subscribe`.
pub async fn key_handler() -> Result<Response, AppError> {
    Ok(Json(serde_json::json!({ "key": service()?.public_key() })).into_response())
}

pub async fn subscribe_handler(
    Extension(session): Extension<SessionState>,
    Json(sub): Json<Subscription>,
) -> Result<Response, AppError> {
    service()?
        .subscribe(&session.user_hash, sub)
        .await
        .map_err(AppError::BadRequest)?;
    Ok(Json(serde_json::json!({ "status": "ok" })).into_response())
}

#[derive(Deserialize)]
pub struct UnsubscribeBody {
    pub endpoint: String,
}

pub async fn unsubscribe_handler(
    Extension(session): Extension<SessionState>,
    Json(body): Json<UnsubscribeBody>,
) -> Result<Response, AppError> {
    service()?
        .unsubscribe(&session.user_hash, &body.endpoint)
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(serde_json::json!({ "status": "ok" })).into_response())
}

#[derive(Deserialize)]
pub struct TestBody {
    /// Seconds to wait before sending (time to lock the phone), at most 10 min.
    #[serde(default)]
    pub delay_secs: u64,
}

/// `POST /api/push/test` — send a test notification to all your devices,
/// after `delay_secs`.
pub async fn test_handler(
    Extension(session): Extension<SessionState>,
    Json(body): Json<TestBody>,
) -> Result<Response, AppError> {
    let push = service()?.clone();
    let delay = body.delay_secs.min(600);
    let user_hash = session.user_hash.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
        if let Err(e) = push.push_test(&user_hash).await {
            tracing::warn!(error = %e, "Test push failed");
        }
    });
    Ok(Json(serde_json::json!({ "status": "scheduled", "delay_secs": delay })).into_response())
}

/// What the app registers (see `crate::native_push`).
#[derive(Deserialize)]
pub struct NativeBody {
    pub device_id: String,
    pub push_ref: String,
    pub p256dh: String,
    pub auth: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "android")]
    pub platform: String,
}

fn android() -> String {
    "android".to_string()
}

/// `POST /api/push/native`: add or refresh a device running the app (the same
/// `device_id` replaces its ref and keys, the same ref under a new
/// `device_id` replaces that device, at most 10 per user). Answers the id it
/// has in `GET /api/push/devices`.
pub async fn native_register_handler(
    Extension(session): Extension<SessionState>,
    Json(b): Json<NativeBody>,
) -> Result<Response, AppError> {
    let push = service()?;
    if !push.native_enabled() {
        return Err(AppError::ServiceUnavailable("Push to the app is not set up on this server".to_string()));
    }
    let id = super::sessions::native_list_id(&b.device_id);
    let device = crate::db::push::NativeDeviceRow {
        device_id: b.device_id,
        push_ref: b.push_ref,
        p256dh: b.p256dh,
        auth: b.auth,
        name: b.name.trim().to_string(),
        platform: b.platform,
        created_at: 0,
        gone_since: None,
    };
    // A ref the relay rejects is refused with its code (`invalid_ref`,
    // `unknown_ref`) in the message: the app then registers a fresh token.
    push.register_native(&session.user_hash, device).await.map_err(|e| AppError::BadRequest(e.to_string()))?;
    Ok(Json(serde_json::json!({ "id": id })).into_response())
}

/// `DELETE /api/push/native/{device_id}`: stop push to this app device.
pub async fn native_remove_handler(
    Extension(session): Extension<SessionState>,
    Path(device_id): Path<String>,
) -> Result<Response, AppError> {
    service()?
        .unregister_native(&session.user_hash, &device_id)
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(serde_json::json!({ "status": "ok" })).into_response())
}

/// This module's routes (`routes::registry`): signed in, with CSRF; the
/// pictures in notifications without either.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, post, delete};

    // Pictures in notifications: signed per user, picture and a few
    // minutes, cookie-less (crate::push_images).
    let pictures = Routes::new().route("/push/img/{token}", get(crate::push_images::serve)).demo_hidden();

    Routes::new()
        .route("/push/key", get(key_handler))
        .demo_hidden()
        .route("/push/subscribe", post(subscribe_handler))
        .demo_hidden()
        .route("/push/unsubscribe", post(unsubscribe_handler))
        .demo_hidden()
        .route("/push/test", post(test_handler))
        .demo_hidden()
        .route("/push/devices", get(super::sessions::list_push_devices))
        .demo_hidden()
        .route("/push/devices/{id}", delete(super::sessions::remove_push_device))
        .demo_hidden()
        .route("/push/native", post(native_register_handler))
        .demo_hidden()
        .route("/push/native/{device_id}", delete(native_remove_handler))
        .demo_hidden()
        .authed()
        .merge(pictures)
}
