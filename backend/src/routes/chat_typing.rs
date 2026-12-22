//! Typing notifications (feature `matrix`).
//!
//! - `PUT /api/chat/rooms/{id}/typing` `{typing}` → `{status: "ok" | "off"}`:
//!   the user is typing in a room (`true`, repeated every few seconds while
//!   they type) or stopped (`false`: sent, cleared, left the room). The SDK
//!   sends a notice with a 4-second timeout and at most one every 3 seconds,
//!   so a client that stops asking stops showing by itself. With Settings →
//!   Chat → *Show when I'm typing* off nothing is sent (`off`); a stop is
//!   always sent, so turning the setting off mid-word clears the notice.
//! - WebSocket: `ChatTyping {room, users: [{user_id, name}]}`, the people
//!   typing in a room now (not the user or their own network accounts), an
//!   empty list when nobody is (see [`typing_users`]).

use std::sync::Arc;

use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;

use super::chat::joined;

#[derive(Deserialize)]
pub struct TypingBody {
    pub typing: bool,
}

pub async fn typing(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
    Json(b): Json<TypingBody>,
) -> Result<Response, AppError> {
    let (_, room) = joined(&session.user_hash, &id).await?;
    if b.typing
        && !db::pool::with_user_db(&db_pool_manager, &session.user_hash, db::display_preferences::chat_send_typing)
            .await
            .map_err(AppError::InternalError)?
    {
        return Ok(Json(json!({ "status": "off" })).into_response());
    }
    // Typing is a hint: a homeserver that refuses it is not the user's problem.
    if let Err(e) = room.typing_notice(b.typing).await {
        tracing::debug!(error = %e, "Matrix: typing notice");
    }
    Ok(Json(json!({ "status": "ok" })).into_response())
}

/// The people in a typing event to show: not the user (`own`: the user or
/// one of their network accounts), in the order the homeserver gave, each
/// once.
pub fn typing_users<'a>(ids: impl IntoIterator<Item = &'a str>, own: impl Fn(&str) -> bool) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for id in ids {
        if !own(id) && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}


/// This module's routes (`routes::registry`): signed in, with CSRF; slow ones logged (`matrix::timing`).
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::put;

    Routes::new()
        .route("/chat/rooms/{id}/typing", put(typing))
        .demo(Method::PUT, Demo::Write)
        // Slow requests opening a room, with where the time went (#101).
        .layer(axum::middleware::from_fn(crate::matrix::timing::slow_requests))
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_users_leave_out_the_user_and_repeats() {
        let own = |id: &str| id == "@me:example.org" || id == "@whatsapp_46700000000:example.org";
        assert_eq!(
            typing_users(["@a:example.org", "@me:example.org", "@b:example.org", "@a:example.org", "@whatsapp_46700000000:example.org"], own),
            vec!["@a:example.org", "@b:example.org"]
        );
        assert!(typing_users([], own).is_empty(), "nobody typing");
        assert!(typing_users(["@me:example.org"], own).is_empty(), "only the user");
    }
}
