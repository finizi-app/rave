//! The Activity log (see `crate::activity_log`): each user reads only their
//! own, from their own database. Read-only, but for the retention setting.

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use crate::auth::session::SessionState;
use crate::db;
use crate::db::activity_log::{Filter, MAX_RETENTION_DAYS};
use crate::error::{codes, AppError};

/// `GET /api/activity` filters. Lists are comma separated.
#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    /// "account:<id>", or a source alone ("account").
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub from: Option<i64>,
    #[serde(default)]
    pub to: Option<i64>,
    /// Only what changed mail at the source.
    #[serde(default)]
    pub changes: Option<bool>,
    /// The hourly summaries of quiet checks too.
    #[serde(default)]
    pub quiet: Option<bool>,
    /// Words in a message's subject or sender.
    #[serde(default)]
    pub q: Option<String>,
    /// The `next` of the page before.
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

fn invalid(field: &str) -> AppError {
    AppError::BadRequest(format!("Invalid {field}")).with_code(codes::INVALID_SETTING).with_detail(field.to_string())
}

/// A list of plain names (letters, digits, `_`).
fn names(v: Option<&str>, field: &str) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for part in v.unwrap_or_default().split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part.len() > 40 || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(invalid(field));
        }
        out.push(part.to_string());
    }
    if out.len() > 20 {
        return Err(invalid(field));
    }
    Ok(out)
}

pub fn filter(q: &ListQuery) -> Result<Filter, AppError> {
    let source = match q.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => {
            let (source, id) = s.split_once(':').unwrap_or((s, ""));
            let mut src = names(Some(source), "source")?;
            if src.len() != 1 || id.len() > 64 || id.chars().any(|c| c.is_control()) {
                return Err(invalid("source"));
            }
            Some((src.remove(0), id.to_string()))
        }
    };
    let cursor = match q.cursor.as_deref().filter(|c| !c.is_empty()) {
        Some(c) => Some(db::activity_log::parse_cursor(c).ok_or_else(|| invalid("cursor"))?),
        None => None,
    };
    let text = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(|t| t.chars().take(200).collect());
    Ok(Filter {
        source,
        kinds: names(q.kind.as_deref(), "kind")?,
        outcomes: names(q.outcome.as_deref(), "outcome")?,
        from: q.from,
        to: q.to,
        changes: q.changes.unwrap_or(false),
        quiet: q.quiet.unwrap_or(false),
        text,
        before: cursor,
        limit: q.limit.unwrap_or(50),
    })
}

/// `GET /api/activity`: a page of the log, newest first.
pub async fn list(
    Extension(session): Extension<SessionState>,
    Extension(dbm): Extension<Arc<db::pool::DbPoolManager>>,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let f = filter(&q)?;
    let page = db::pool::with_user_db(&dbm, &session.user_hash, move |c| db::activity_log::list(c, &f))
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(page).into_response())
}

#[derive(Debug, Default, Deserialize)]
pub struct MessagesQuery {
    #[serde(default)]
    pub q: Option<String>,
}

/// `GET /api/activity/{id}/messages`: the messages an entry changed (or tried to).
pub async fn messages(
    Extension(session): Extension<SessionState>,
    Extension(dbm): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Query(q): Query<MessagesQuery>,
) -> Result<Response, AppError> {
    let text: Option<String> = q.q.map(|t| t.chars().take(200).collect());
    let rows = db::pool::with_user_db(&dbm, &session.user_hash, move |c| db::activity_log::messages(c, id, text.as_deref()))
        .await
        .map_err(AppError::InternalError)?
        .ok_or_else(|| AppError::NotFound("No such entry".into()))?;
    Ok(Json(serde_json::json!({ "messages": rows })).into_response())
}

/// `GET /api/activity/sources`: who appears in the log (for its filter).
pub async fn sources(
    Extension(session): Extension<SessionState>,
    Extension(dbm): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let rows = db::pool::with_user_db(&dbm, &session.user_hash, db::activity_log::sources)
        .await
        .map_err(AppError::InternalError)?;
    let list: Vec<_> = rows.into_iter().map(|(source, id, name)| serde_json::json!({ "source": source, "id": id, "name": name })).collect();
    Ok(Json(serde_json::json!({ "sources": list })).into_response())
}

/// `GET /api/settings/activity`
pub async fn get_settings(
    Extension(session): Extension<SessionState>,
    Extension(dbm): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let days = db::pool::with_user_db(&dbm, &session.user_hash, db::activity_log::retention_days)
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(serde_json::json!({ "retention_days": days, "max_retention_days": MAX_RETENTION_DAYS })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct SettingsInput {
    pub retention_days: u32,
}

/// `PUT /api/settings/activity`: how many days the log keeps (1–365).
pub async fn update_settings(
    Extension(session): Extension<SessionState>,
    Extension(dbm): Extension<Arc<db::pool::DbPoolManager>>,
    Json(input): Json<SettingsInput>,
) -> Result<Response, AppError> {
    let days = input.retention_days;
    if !(1..=MAX_RETENTION_DAYS).contains(&days) {
        return Err(invalid("retention_days"));
    }
    db::pool::with_user_db(&dbm, &session.user_hash, move |c| db::activity_log::set_retention_days(c, days))
        .await
        .map_err(AppError::InternalError)?;
    // A shorter period takes effect now, not at the next maintenance pass.
    crate::activity_log::expire(&dbm, &session.user_hash).await;
    Ok(Json(serde_json::json!({ "retention_days": days, "max_retention_days": MAX_RETENTION_DAYS })).into_response())
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::get;

    Routes::new()
        .route("/settings/activity", get(get_settings).put(update_settings))
        .route("/activity", get(list))
        .route("/activity/sources", get(sources))
        .route("/activity/{id}/messages", get(messages))
        .authed()
}
