//! Saved searches: a search kept under a name and listed with the folders
//! (like Thunderbird's virtual folders or a Gmail filter view). Stored per user,
//! so every device shows the same ones. `?kind=chat` works on the chat list's
//! saved filters instead (chips over the chats); mail is the default.

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;

const MAX_NAME: usize = 100;
const MAX_QUERY: usize = 500;
const MAX_SAVED: i64 = 100;

#[derive(Serialize)]
pub struct SavedSearch {
    id: i64,
    name: String,
    query: String,
}

/// `?kind=mail|chat`: which list (mail when left out).
#[derive(Deserialize, Default)]
pub struct KindParam {
    kind: Option<String>,
}

impl KindParam {
    fn kind(&self) -> Result<&'static str, AppError> {
        match self.kind.as_deref().map(str::trim) {
            None | Some("") | Some("mail") => Ok("mail"),
            Some("chat") => Ok("chat"),
            Some(_) => Err(AppError::BadRequest("Unknown kind".into())),
        }
    }
}

#[derive(Deserialize)]
pub struct SavedSearchBody {
    name: Option<String>,
    query: Option<String>,
}

fn list(conn: &Connection, kind: &str) -> Result<Vec<SavedSearch>, String> {
    let mut stmt = conn
        .prepare("SELECT id, name, query FROM saved_searches WHERE kind = ?1 ORDER BY position, id")
        .map_err(|e| e.to_string())?;
    stmt.query_map([kind], |r| Ok(SavedSearch { id: r.get(0)?, name: r.get(1)?, query: r.get(2)? }))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

fn clean(value: Option<String>, max: usize, what: &str) -> Result<Option<String>, AppError> {
    match value.map(|v| v.split_whitespace().collect::<Vec<_>>().join(" ")) {
        Some(v) if v.is_empty() => Err(AppError::BadRequest(format!("The {what} is empty"))),
        Some(v) if v.chars().count() > max => Err(AppError::BadRequest(format!("The {what} is too long"))),
        v => Ok(v),
    }
}

/// `GET /api/search/saved[?kind=chat]`
pub async fn get_saved(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Query(k): Query<KindParam>,
) -> Result<Response, AppError> {
    let kind = k.kind()?;
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| list(conn, kind))
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}

/// Saves `query` under `name` in the `kind` list, unless that list has the
/// same search already (then it is left as it is).
fn insert(conn: &Connection, name: &str, query: &str, kind: &str) -> Result<(), String> {
    let exists: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM saved_searches WHERE kind = ?1 AND query = ?2)", params![kind, query], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if exists {
        return Ok(());
    }
    let count: i64 = conn
        .query_row("SELECT count(*) FROM saved_searches WHERE kind = ?1", [kind], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if count >= MAX_SAVED {
        return Err(format!("At most {MAX_SAVED} saved searches"));
    }
    conn.execute(
        "INSERT INTO saved_searches (name, query, position, kind)
         VALUES (?1, ?2, COALESCE((SELECT MAX(position) FROM saved_searches), 0) + 1, ?3)",
        params![name, query, kind],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// `POST /api/search/saved[?kind=chat] {name, query}` - returns the new list
/// (unchanged when that list has the same search already).
pub async fn create_saved(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Query(k): Query<KindParam>,
    Json(body): Json<SavedSearchBody>,
) -> Result<Response, AppError> {
    let kind = k.kind()?;
    let query = clean(body.query, MAX_QUERY, "search")?.ok_or_else(|| AppError::BadRequest("No search".into()))?;
    let name = clean(body.name, MAX_NAME, "name")?.unwrap_or_else(|| query.chars().take(MAX_NAME).collect());
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| {
        insert(conn, &name, &query, kind)?;
        list(conn, kind)
    })
    .await
    .map_err(AppError::BadRequest)?;
    Ok(Json(v).into_response())
}

/// `PUT /api/search/saved/{id}[?kind=chat] {name?, query?}` - rename or change the search.
pub async fn update_saved(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Query(k): Query<KindParam>,
    Json(body): Json<SavedSearchBody>,
) -> Result<Response, AppError> {
    let kind = k.kind()?;
    let name = clean(body.name, MAX_NAME, "name")?;
    let query = clean(body.query, MAX_QUERY, "search")?;
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| {
        conn.execute(
            "UPDATE saved_searches SET name = COALESCE(?1, name), query = COALESCE(?2, query) WHERE id = ?3 AND kind = ?4",
            params![name, query, id, kind],
        )
        .map_err(|e| e.to_string())?;
        list(conn, kind)
    })
    .await
    .map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}

/// `DELETE /api/search/saved/{id}[?kind=chat]`
pub async fn delete_saved(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Query(k): Query<KindParam>,
) -> Result<Response, AppError> {
    let kind = k.kind()?;
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| {
        conn.execute("DELETE FROM saved_searches WHERE id = ?1 AND kind = ?2", params![id, kind])
            .map_err(|e| e.to_string())?;
        list(conn, kind)
    })
    .await
    .map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}


/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::{get, put};

    Routes::new()
        .route(
            "/search/saved",
            get(get_saved).post(create_saved),
        )
        .demo_capped(Method::POST, Demo::Write, "saved_searches", 20)
        .route(
            "/search/saved/{id}",
            put(update_saved).delete(delete_saved),
        )
        .demo(Method::PUT, Demo::Write)
        .demo(Method::DELETE, Demo::Write)
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_in_creation_order() {
        let conn = crate::db::pool::open_test_db();
        for (n, q) in [("Receipts", "has:attachment from:shop"), ("Starred", "is:starred")] {
            conn.execute(
                "INSERT INTO saved_searches (name, query, position)
                 VALUES (?1, ?2, COALESCE((SELECT MAX(position) FROM saved_searches), 0) + 1)",
                params![n, q],
            )
            .unwrap();
        }
        let v = list(&conn, "mail").unwrap();
        assert_eq!(v.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Receipts", "Starred"]);
    }

    #[test]
    fn mail_and_chat_lists_are_apart() {
        let conn = crate::db::pool::open_test_db();
        conn.execute("INSERT INTO saved_searches (name, query, position) VALUES ('Receipts', 'has:attachment', 1)", []).unwrap();
        conn.execute(
            "INSERT INTO saved_searches (name, query, position, kind) VALUES ('Work', 'network:slack is:unread', 2, 'chat')",
            [],
        )
        .unwrap();
        assert_eq!(list(&conn, "mail").unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Receipts"]);
        assert_eq!(list(&conn, "chat").unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Work"]);
    }

    #[test]
    fn the_same_search_is_saved_once_per_list() {
        let conn = crate::db::pool::open_test_db();
        insert(&conn, "Groups", "is:group", "chat").unwrap();
        insert(&conn, "More groups", "is:group", "chat").unwrap();
        insert(&conn, "Groups", "is:group", "mail").unwrap();
        assert_eq!(list(&conn, "chat").unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Groups"]);
        assert_eq!(list(&conn, "mail").unwrap().len(), 1, "another list may have it");
    }

    #[test]
    fn kinds() {
        assert_eq!(KindParam::default().kind().unwrap(), "mail");
        assert_eq!(KindParam { kind: Some("chat".into()) }.kind().unwrap(), "chat");
        assert!(KindParam { kind: Some("calendar".into()) }.kind().is_err());
    }

    #[test]
    fn cleaning() {
        assert_eq!(clean(Some("  a   b ".into()), 10, "name").unwrap().as_deref(), Some("a b"));
        assert!(clean(Some("   ".into()), 10, "name").is_err());
        assert!(clean(Some("x".repeat(11)), 10, "name").is_err());
        assert_eq!(clean(None, 10, "name").unwrap(), None);
    }
}
