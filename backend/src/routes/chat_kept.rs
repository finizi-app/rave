//! Messages others delete, kept on the user's request (feature `matrix`;
//! `db::chat_kept`, `matrix::index`):
//!
//! - `GET /api/chat/keep-deleted` → `{enabled, kept}`;
//! - `PUT /api/chat/keep-deleted` `{enabled}` → the same. Off stops keeping
//!   new ones; those kept stay until deleted;
//! - `DELETE /api/chat/kept` → `{deleted}`: every kept message deleted, from
//!   search too.
//!
//! Refused in the demo (not on its list of writes).

use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use crate::auth::session::SessionState;
use crate::db::{self, chat_kept};
use crate::error::AppError;
use crate::search::chat::Removal;
use crate::search::engine::SearchEngine;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeepBody {
    pub enabled: bool,
}

async fn state(pool: &Arc<db::pool::DbPoolManager>, user: &str) -> Result<Response, AppError> {
    let (enabled, counts) = db::pool::with_user_db(pool, user, |c| Ok((chat_kept::enabled(c)?, chat_kept::counts(c)?)))
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(json!({ "enabled": enabled, "kept": counts.kept })).into_response())
}

/// `GET /api/chat/keep-deleted`.
pub async fn get(Extension(session): Extension<SessionState>, Extension(pool): Extension<Arc<db::pool::DbPoolManager>>) -> Result<Response, AppError> {
    state(&pool, &session.user_hash).await
}

/// `PUT /api/chat/keep-deleted` `{enabled}`.
pub async fn set(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(b): Json<KeepBody>,
) -> Result<Response, AppError> {
    let on = b.enabled;
    db::pool::with_user_db(&pool, &session.user_hash, move |c| chat_kept::set_enabled(c, on)).await.map_err(AppError::InternalError)?;
    state(&pool, &session.user_hash).await
}

/// `DELETE /api/chat/kept`: delete every kept message (the setting stays
/// as it is).
pub async fn purge(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(engine): Extension<Arc<SearchEngine>>,
) -> Result<Response, AppError> {
    let gone = db::pool::with_user_db(&pool, &session.user_hash, chat_kept::purge).await.map_err(AppError::InternalError)?;
    let n = gone.len();
    let user = session.user_hash.clone();
    if !gone.is_empty() && engine.has_chat_index(&user) {
        let removals: Vec<Removal> = gone.into_iter().map(|(account, room, event_id)| Removal { account, room, event_id }).collect();
        tokio::task::spawn_blocking(move || engine.open_chat_index(&user)?.apply_if(Vec::new(), &removals, &|| true).map(|_| ()))
            .await
            .map_err(|e| AppError::InternalError(e.to_string()))?
            .map_err(AppError::InternalError)?;
    }
    Ok(Json(json!({ "deleted": n })).into_response())
}


/// This module's routes (`routes::registry`): signed in, with CSRF; slow ones logged (`matrix::timing`).
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, delete};

    Routes::new()
        .route("/chat/keep-deleted", get(self::get).put(set))
        .route("/chat/kept", delete(purge))
        // Slow requests opening a room, with where the time went (#101).
        .layer(axum::middleware::from_fn(crate::matrix::timing::slow_requests))
        .authed()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::db::chat_kept::{Kept, KIND_DELETED, KIND_DISAPPEARED};

    fn kept() -> Kept {
        Kept {
            account: "main".into(),
            event_id: "$1".into(),
            room_id: "!r:example.org".into(),
            sender: "@whatsapp_1:example.org".into(),
            ts: 1000,
            msgtype: "m.text".into(),
            body: "see you at eight".into(),
            kind: KIND_DELETED.into(),
            deleted_at: 5,
            ..Default::default()
        }
    }

    #[test]
    fn a_kept_text_shows_as_it_was_marked_and_without_actions() {
        let mut m = json!({"event_id": "$1", "kind": "redacted", "body": null, "editable": true, "redactable": true});
        crate::routes::chat::apply_kept(&mut m, &kept());
        assert_eq!(m["kind"], "message");
        assert_eq!(m["body"], "see you at eight");
        assert_eq!(m["deleted"], json!({"kind": "deleted", "at": 5000}));
        assert_eq!((m["editable"].as_bool(), m["redactable"].as_bool()), (Some(false), Some(false)));
    }

    #[test]
    fn a_kept_file_shows_its_file() {
        let mut m = json!({"event_id": "$1", "kind": "redacted"});
        let k = Kept {
            msgtype: "m.image".into(),
            body: String::new(),
            filename: "beach.jpg".into(),
            media: Some(r#"{"msgtype":"m.image","body":"beach.jpg","url":"mxc://example.org/a","info":{"mimetype":"image/jpeg","size":12}}"#.into()),
            kind: KIND_DISAPPEARED.into(),
            ..kept()
        };
        crate::routes::chat::apply_kept(&mut m, &k);
        assert_eq!(m["kind"], "media");
        assert_eq!(m["msgtype"], "m.image");
        assert!(m["media"].is_object(), "{m}");
        assert_eq!(m["deleted"]["kind"], "disappeared");
    }
}
