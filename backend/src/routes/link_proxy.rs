use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, Query};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::link_proxy::{LinkProxySecret, verify};

/// Query params for GET /api/link/{user}
#[derive(Deserialize)]
pub struct LinkParams {
    /// Base64url-encoded destination URL
    pub u: String,
    /// Unix expiry timestamp
    pub exp: i64,
    /// Hex-encoded HMAC tag (first 16 bytes of HMAC-SHA256)
    pub s: String,
}

/// Signed like the image proxy (over URL, user and expiry), so it needs no
/// session: a link opens in a new tab, which sends no active-account header.
pub async fn redirect(
    Path(user_hash): Path<String>,
    secret: Option<Extension<Arc<LinkProxySecret>>>,
    Query(params): Query<LinkParams>,
) -> Response {
    let Some(Extension(secret)) = secret else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match verify(&secret.0, &params.u, params.exp, &params.s, &user_hash) {
        Ok(url) => {
            let mut res = Response::new(axum::body::Body::empty());
            *res.status_mut() = StatusCode::FOUND;
            if let Ok(v) = HeaderValue::from_str(&url) {
                res.headers_mut().insert(header::LOCATION, v);
            }
            res.headers_mut().insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            );
            res
        }
        Err(reason) => {
            tracing::warn!("Link proxy rejected: {reason}");
            let mut res = Response::new(axum::body::Body::from(
                format!("Link invalid or expired: {reason}"),
            ));
            *res.status_mut() = StatusCode::BAD_REQUEST;
            res
        }
    }
}

/// The link proxy (`routes::registry`): signed like the image proxy,
/// cookie-less; 404 unless LINK_PROXY_ENABLED.
pub(crate) fn routes() -> crate::routes::Routes {
    crate::routes::Routes::new().route("/link/{user}", axum::routing::get(redirect)).demo_hidden()
}
