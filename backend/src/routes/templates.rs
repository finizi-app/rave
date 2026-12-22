//! Templates (canned replies): a name, an optional subject and an HTML body,
//! inserted at the cursor from the compose editor. Stored per user, so every
//! device shows the same ones.

use std::sync::Arc;

use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;

const MAX_NAME: usize = 100;
const MAX_SUBJECT: usize = 500;
/// Bytes; leaves room for a small inline (data URL) image.
const MAX_BODY: usize = 1_000_000;
const MAX_TEMPLATES: i64 = 200;

#[derive(Serialize, Debug, PartialEq)]
pub struct Template {
    id: i64,
    name: String,
    subject: String,
    body_html: String,
}

#[derive(Deserialize, Default)]
pub struct TemplateBody {
    name: Option<String>,
    subject: Option<String>,
    body_html: Option<String>,
}

/// A request body checked and normalised: whitespace in the name and subject
/// collapsed, lengths limited. `None` fields are left unchanged on update.
#[derive(Debug, Default)]
struct Cleaned {
    name: Option<String>,
    subject: Option<String>,
    body_html: Option<String>,
}

fn one_line(v: &str) -> String {
    v.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clean(body: TemplateBody) -> Result<Cleaned, AppError> {
    let name = match body.name.map(|n| one_line(&n)) {
        Some(n) if n.is_empty() => return Err(AppError::BadRequest("The name is empty".into()).with_code(crate::error::codes::NAME_REQUIRED)),
        Some(n) if n.chars().count() > MAX_NAME => return Err(AppError::BadRequest("The name is too long".into()).with_code(crate::error::codes::NAME_TOO_LONG)),
        n => n,
    };
    let subject = match body.subject.map(|s| one_line(&s)) {
        Some(s) if s.chars().count() > MAX_SUBJECT => {
            return Err(AppError::BadRequest("The subject is too long".into()).with_code(crate::error::codes::SUBJECT_TOO_LONG));
        }
        s => s,
    };
    if body.body_html.as_ref().is_some_and(|b| b.len() > MAX_BODY) {
        return Err(AppError::BadRequest("The template is too large".into()).with_code(crate::error::codes::TEMPLATE_TOO_LARGE));
    }
    Ok(Cleaned { name, subject, body_html: body.body_html })
}

fn list(conn: &Connection) -> Result<Vec<Template>, String> {
    let mut stmt = conn
        .prepare("SELECT id, name, subject, body_html FROM templates ORDER BY position, id")
        .map_err(|e| e.to_string())?;
    stmt.query_map([], |r| {
        Ok(Template { id: r.get(0)?, name: r.get(1)?, subject: r.get(2)?, body_html: r.get(3)? })
    })
    .map_err(|e| e.to_string())?
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| e.to_string())
}

fn insert(conn: &Connection, name: &str, subject: &str, body_html: &str) -> Result<(), String> {
    let count: i64 = conn
        .query_row("SELECT count(*) FROM templates", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if count >= MAX_TEMPLATES {
        return Err(format!("At most {MAX_TEMPLATES} templates"));
    }
    conn.execute(
        "INSERT INTO templates (name, subject, body_html, position)
         VALUES (?1, ?2, ?3, COALESCE((SELECT MAX(position) FROM templates), 0) + 1)",
        params![name, subject, body_html],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Changes the given fields; false when there is no such template.
fn update(conn: &Connection, id: i64, c: &Cleaned) -> Result<bool, String> {
    let n = conn
        .execute(
            "UPDATE templates SET name = COALESCE(?1, name), subject = COALESCE(?2, subject),
                    body_html = COALESCE(?3, body_html)
             WHERE id = ?4",
            params![c.name, c.subject, c.body_html, id],
        )
        .map_err(|e| e.to_string())?;
    Ok(n > 0)
}

fn remove(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM templates WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
    Ok(())
}

/// `GET /api/templates`
pub async fn get_templates(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let v = db::pool::with_user_db(&pool, &session.user_hash, list).await.map_err(AppError::InternalError)?;
    Ok(Json(v).into_response())
}

/// `POST /api/templates {name, subject?, body_html}` - returns the new list.
pub async fn create_template(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<TemplateBody>,
) -> Result<Response, AppError> {
    let c = clean(body)?;
    let name = c.name.ok_or_else(|| AppError::BadRequest("No name".into()).with_code(crate::error::codes::NAME_REQUIRED))?;
    let subject = c.subject.unwrap_or_default();
    let body_html = c.body_html.unwrap_or_default();
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| {
        insert(conn, &name, &subject, &body_html)?;
        list(conn)
    })
    .await
    .map_err(AppError::BadRequest)?;
    Ok(Json(v).into_response())
}

/// `PUT /api/templates/{id} {name?, subject?, body_html?}` - returns the new list.
pub async fn update_template(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(body): Json<TemplateBody>,
) -> Result<Response, AppError> {
    let c = clean(body)?;
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| {
        if update(conn, id, &c)? { list(conn).map(Some) } else { Ok(None) }
    })
    .await
    .map_err(AppError::InternalError)?
    .ok_or_else(|| AppError::NotFound("No such template".into()))?;
    Ok(Json(v).into_response())
}

/// `DELETE /api/templates/{id}` - returns the new list.
pub async fn delete_template(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let v = db::pool::with_user_db(&pool, &session.user_hash, move |conn| {
        remove(conn, id)?;
        list(conn)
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
        .route("/templates", get(get_templates).post(create_template))
        .demo_capped(Method::POST, Demo::Write, "templates", 20)
        .route(
            "/templates/{id}",
            put(update_template).delete(delete_template),
        )
        .demo(Method::PUT, Demo::Write)
        .demo(Method::DELETE, Demo::Write)
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(name: Option<&str>, subject: Option<&str>, html: Option<&str>) -> TemplateBody {
        TemplateBody {
            name: name.map(Into::into),
            subject: subject.map(Into::into),
            body_html: html.map(Into::into),
        }
    }

    #[test]
    fn create_list_update_delete() {
        let conn = crate::db::pool::open_test_db();
        insert(&conn, "Thanks", "", "<p>Thank you!</p>").unwrap();
        insert(&conn, "Invoice", "Your invoice", "<p>Hi {first_name}</p>").unwrap();

        let v = list(&conn).unwrap();
        assert_eq!(v.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Thanks", "Invoice"]);
        assert_eq!(v[1].subject, "Your invoice");
        assert_eq!(v[1].body_html, "<p>Hi {first_name}</p>");

        // Rename only: subject and body stay.
        let id = v[1].id;
        let c = clean(body(Some("  Invoice   reminder "), None, None)).unwrap();
        assert!(update(&conn, id, &c).unwrap());
        let t = &list(&conn).unwrap()[1];
        assert_eq!(t.name, "Invoice reminder");
        assert_eq!(t.subject, "Your invoice");
        assert_eq!(t.body_html, "<p>Hi {first_name}</p>");

        // An empty subject clears it; a new body replaces the old one.
        let c = clean(body(None, Some(""), Some("<p>New</p>"))).unwrap();
        assert!(update(&conn, id, &c).unwrap());
        let t = &list(&conn).unwrap()[1];
        assert_eq!((t.subject.as_str(), t.body_html.as_str()), ("", "<p>New</p>"));

        assert!(!update(&conn, 9999, &c).unwrap());

        remove(&conn, v[0].id).unwrap();
        let v = list(&conn).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "Invoice reminder");
    }

    #[test]
    fn limit_on_count() {
        let conn = crate::db::pool::open_test_db();
        for i in 0..MAX_TEMPLATES {
            insert(&conn, &format!("t{i}"), "", "").unwrap();
        }
        assert!(insert(&conn, "one too many", "", "").is_err());
    }

    #[test]
    fn cleaning() {
        let c = clean(body(Some(" a \n b "), Some("  Re:  x "), Some("<p> keep  </p>"))).unwrap();
        assert_eq!(c.name.as_deref(), Some("a b"));
        assert_eq!(c.subject.as_deref(), Some("Re: x"));
        assert_eq!(c.body_html.as_deref(), Some("<p> keep  </p>"));
        assert!(clean(body(Some("   "), None, None)).is_err());
        assert!(clean(body(Some(&"x".repeat(MAX_NAME + 1)), None, None)).is_err());
        assert!(clean(body(None, Some(&"x".repeat(MAX_SUBJECT + 1)), None)).is_err());
        assert!(clean(body(None, None, Some(&"x".repeat(MAX_BODY + 1)))).is_err());
        assert!(clean(TemplateBody::default()).unwrap().name.is_none());
    }
}
