//! The user's latest searches, kept on the server so every device shows them
//! under the search field.

use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rusqlite::{Connection, params};
use serde::Deserialize;

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;

/// How many searches are kept.
const KEEP: usize = 10;
const MAX_LEN: usize = 500;

#[derive(Deserialize)]
pub struct QueryBody {
    query: String,
}

#[derive(Deserialize)]
pub struct RemoveBody {
    query: Option<String>,
}

fn list(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT query FROM recent_searches ORDER BY used_at DESC LIMIT ?1")
        .map_err(|e| e.to_string())?;
    stmt.query_map(params![KEEP as i64], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<String>, _>>()
        .map_err(|e| e.to_string())
}

fn add(conn: &Connection, query: &str) -> Result<Vec<String>, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    conn.execute(
        // Strictly after the newest one, so order holds within a millisecond.
        "INSERT INTO recent_searches (query, used_at)
         VALUES (?1, MAX(?2, COALESCE((SELECT MAX(used_at) FROM recent_searches), 0) + 1))
         ON CONFLICT(query) DO UPDATE SET used_at = excluded.used_at",
        params![query, now],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM recent_searches WHERE query NOT IN
           (SELECT query FROM recent_searches ORDER BY used_at DESC LIMIT ?1)",
        params![KEEP as i64],
    )
    .map_err(|e| e.to_string())?;
    list(conn)
}

fn remove(conn: &Connection, query: Option<&str>) -> Result<Vec<String>, String> {
    match query {
        Some(q) => conn.execute("DELETE FROM recent_searches WHERE query = ?1", params![q]),
        None => conn.execute("DELETE FROM recent_searches", []),
    }
    .map_err(|e| e.to_string())?;
    list(conn)
}

/// `GET /api/search/recent` - newest first.
pub async fn get_recent(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let v = db::pool::with_user_db(&pool, &session.user_hash, list).await.map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}

/// `POST /api/search/recent {query}` - remember a search; returns the new list.
pub async fn add_recent(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<QueryBody>,
) -> Result<Response, AppError> {
    let query = body.query.trim().to_string();
    if query.is_empty() || query.len() > MAX_LEN {
        return Err(AppError::BadRequest("Invalid search".into()));
    }
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |c| add(c, &query))
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}

/// `POST /api/search/recent/remove {query?}` - forget one search, or all without a query.
pub async fn remove_recent(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<RemoveBody>,
) -> Result<Response, AppError> {
    let query = body.query;
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |c| remove(c, query.as_deref()))
        .await
        .map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}


/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::{get, post};

    Routes::new()
        .route(
            "/search/recent",
            get(get_recent).post(add_recent),
        )
        .demo(Method::POST, Demo::Write)
        .route("/search/recent/remove", post(remove_recent))
        .demo(Method::POST, Demo::Write)
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(include_str!("../../migrations/V039__recent_searches.sql")).unwrap();
        c
    }

    #[test]
    fn keeps_newest_ten_without_duplicates() {
        let c = conn();
        for i in 0..12 {
            add(&c, &format!("q{i}")).unwrap();
        }
        let v = add(&c, "q5").unwrap();
        assert_eq!(v.len(), KEEP);
        assert_eq!(v[0], "q5");
        assert_eq!(v[1], "q11");
        assert!(!v.contains(&"q0".to_string()));
        assert_eq!(v.iter().filter(|q| *q == "q5").count(), 1);
    }

    #[test]
    fn removes_one_or_all() {
        let c = conn();
        add(&c, "a").unwrap();
        add(&c, "b").unwrap();
        assert_eq!(remove(&c, Some("a")).unwrap(), vec!["b"]);
        assert!(remove(&c, None).unwrap().is_empty());
    }
}
