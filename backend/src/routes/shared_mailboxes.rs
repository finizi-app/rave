//! Administration → Users → Shared mailboxes (`crate::shared_mailbox`):
//! the mailboxes, their members, and their connected accounts (the
//! connected-account routes under `/api/admin/shared-mailbox-accounts`,
//! acting as the mailbox). Behind the administrators' guard, two-step and
//! recent re-authentication, like the rest of Administration; never in the demo.

use std::sync::Arc;

use axum::extract::{Path, Query, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use crate::auth::session::SessionState;
use crate::db;
use crate::db::shared_mailboxes::{self as store, Member, Role};
use crate::error::codes;
use crate::routes::AppServices;
use crate::routes::admin::{AdminState, ConfirmRequest, directory_error, log_action_detail};
use crate::routes::auth::json_error;
use crate::shared_mailbox::{self as shared, Ctx, SharedError};

fn error(e: SharedError) -> Response {
    match e {
        SharedError::Unavailable => json_error(
            StatusCode::CONFLICT,
            codes::SHARED_MAILBOX_UNAVAILABLE,
            "Shared mailboxes need the bundled mail server with its current configuration",
        ),
        SharedError::NotFound => json_error(StatusCode::NOT_FOUND, codes::SHARED_MAILBOX_NOT_FOUND, "No such shared mailbox"),
        SharedError::InvalidLogin => json_error(StatusCode::BAD_REQUEST, codes::INVALID_LOGIN, "Not a valid address for a shared mailbox"),
        SharedError::Exists => json_error(StatusCode::CONFLICT, codes::USER_EXISTS, "A user or shared mailbox with this address exists already"),
        SharedError::InvalidName => {
            json_error(StatusCode::BAD_REQUEST, codes::SHARED_MAILBOX_NAME, "The name is empty, too long or has control characters")
        }
        SharedError::InvalidMember(why) => {
            tracing::info!(why = %why, "Shared mailbox: member refused");
            json_error(StatusCode::BAD_REQUEST, codes::SHARED_MAILBOX_MEMBER, "Only users of this server can be members")
        }
        SharedError::MemberLimit => json_error(
            StatusCode::CONFLICT,
            codes::SHARED_MAILBOX_MEMBER_LIMIT,
            "A shared mailbox has at most 20 members",
        ),
        SharedError::Directory(e) => directory_error(e),
        SharedError::Mail(e) => {
            tracing::error!(error = %e, "Shared mailbox: the mail server's doveadm API failed");
            json_error(StatusCode::BAD_GATEWAY, codes::MAIL_ACCESS_FAILED, "The mail server could not be reached")
        }
        SharedError::Db(e) => {
            tracing::error!(error = %e, "Shared mailbox: database error");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred")
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MemberView {
    login: String,
    role: Role,
    /// Being removed (rights still to go in the mail server).
    pending_removal: bool,
}

impl From<Member> for MemberView {
    fn from(m: Member) -> Self {
        MemberView { login: m.login, role: m.role, pending_removal: m.revoking }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MailboxView {
    id: i64,
    login: String,
    name: String,
    created_at: i64,
    created_by: String,
    members: Vec<MemberView>,
    /// Deleted: when, and when the mail is purged.
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    purge_at: Option<i64>,
}

/// `GET /api/admin/shared-mailboxes`: whether they are possible here, and the mailboxes.
pub async fn list(Extension(session): Extension<SessionState>, services: AppServices) -> Response {
    let ctx = Ctx::from_app(&services);
    let available = shared::available(&ctx, &session.email).await;
    let all = db::server::with_server_db_as(&services.server_db, |c| {
        let mailboxes = store::list(c)?;
        let members = store::all_members(c)?;
        Ok::<_, store::SharedDbError>((mailboxes, members))
    })
    .await;
    let (mailboxes, members) = match all {
        Ok(x) => x,
        Err(e) => return error(e.into()),
    };
    let config = services.config.clone();
    let views: Vec<MailboxView> = mailboxes
        .into_iter()
        .map(|m| MailboxView {
            members: members.iter().filter(|x| x.mailbox_id == m.id).cloned().map(MemberView::from).collect(),
            purge_at: m.disabled_at.map(|at| crate::users::deletion::purge_at(&config, at)),
            deleted_at: m.disabled_at,
            id: m.id,
            login: m.login,
            name: m.name,
            created_at: m.created_at,
            created_by: m.created_by,
        })
        .collect();
    let body = serde_json::json!({
        "available": available,
        "mailboxes": views,
        "maxMembers": store::MAX_MEMBERS,
    });
    (StatusCode::OK, Json(body)).into_response()
}

#[derive(Deserialize)]
pub struct CreateRequest {
    pub login: String,
    pub name: String,
}

/// `POST /api/admin/shared-mailboxes`: a new mailbox (no members yet).
pub async fn create(
    Extension(session): Extension<SessionState>,
    Extension(state): Extension<Arc<AdminState>>,
    services: AppServices,
    Json(body): Json<CreateRequest>,
) -> Response {
    let ctx = Ctx::from_app(&services);
    if !shared::available(&ctx, &session.email).await {
        return error(SharedError::Unavailable);
    }
    if !state.take(&session.email) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, codes::RATE_LIMITED, "Too many users added; wait a few minutes");
    }
    match shared::create(&ctx, &session.email, &body.login, &body.name).await {
        Ok(m) => {
            log_action_detail(&services, &session.email, "add_shared_mailbox", &m.login, Some(m.name.clone())).await;
            let view = MailboxView {
                id: m.id,
                login: m.login,
                name: m.name,
                created_at: m.created_at,
                created_by: m.created_by,
                members: Vec::new(),
                deleted_at: None,
                purge_at: None,
            };
            (StatusCode::CREATED, Json(view)).into_response()
        }
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct RenameRequest {
    pub name: String,
}

/// `PUT /api/admin/shared-mailboxes/{id}`: a new name.
pub async fn rename(
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Path(id): Path<i64>,
    Json(body): Json<RenameRequest>,
) -> Response {
    let ctx = Ctx::from_app(&services);
    match shared::rename(&ctx, id, &body.name).await {
        Ok(m) => {
            log_action_detail(&services, &session.email, "rename_shared_mailbox", &m.login, Some(m.name.clone())).await;
            (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
        }
        Err(e) => error(e),
    }
}

/// `POST /api/admin/shared-mailboxes/{id}/delete`: delete it (its address
/// typed again): members removed now, the mail purged after the grace period.
pub async fn delete_mailbox(
    Extension(session): Extension<SessionState>,
    Extension(state): Extension<Arc<AdminState>>,
    services: AppServices,
    Path(id): Path<i64>,
    Json(body): Json<ConfirmRequest>,
) -> Response {
    let ctx = Ctx::from_app(&services);
    let mailbox = match shared::get_active(&ctx, id).await {
        Ok(m) => m,
        Err(e) => return error(e),
    };
    if body.confirm.trim().to_lowercase() != mailbox.login {
        return json_error(StatusCode::BAD_REQUEST, codes::CONFIRMATION_MISMATCH, "Type the mailbox's address to confirm");
    }
    if !state.take(&session.email) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, codes::RATE_LIMITED, "Too many changes; wait a few minutes");
    }
    match shared::delete(&services, &ctx, &session.email, id).await {
        Ok(at) => {
            let purge_at = crate::users::deletion::purge_at(&services.config, at);
            let detail = format!("mail kept until {}", chrono::DateTime::from_timestamp(purge_at, 0).unwrap_or_default().format("%Y-%m-%d"));
            log_action_detail(&services, &session.email, "delete_shared_mailbox", &mailbox.login, Some(detail)).await;
            (StatusCode::OK, Json(serde_json::json!({ "deletedAt": at, "purgeAt": purge_at }))).into_response()
        }
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct MemberRequest {
    pub role: String,
}

/// `PUT /api/admin/shared-mailboxes/{id}/members/{login}`: add a member or change their role.
pub async fn set_member(
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Path((id, login)): Path<(i64, String)>,
    Json(body): Json<MemberRequest>,
) -> Response {
    let Some(role) = Role::parse(&body.role) else {
        return json_error(StatusCode::BAD_REQUEST, codes::INVALID_SETTING, "The role is read or send");
    };
    let ctx = Ctx::from_app(&services);
    let mailbox = match shared::get_active(&ctx, id).await {
        Ok(m) => m,
        Err(e) => return error(e),
    };
    match shared::set_member(&ctx, &session.email, id, &login, role).await {
        Ok(()) => {
            let detail = format!("{}: {}", login.trim().to_lowercase(), role.as_str());
            log_action_detail(&services, &session.email, "set_shared_member", &mailbox.login, Some(detail)).await;
            (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
        }
        Err(e) => error(e),
    }
}

/// `DELETE /api/admin/shared-mailboxes/{id}/members/{login}`: remove a member
/// (`shared_mailbox::remove_member` says in which order).
pub async fn remove_member(
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Path((id, login)): Path<(i64, String)>,
) -> Response {
    let ctx = Ctx::from_app(&services);
    let mailbox = match shared::get_active(&ctx, id).await {
        Ok(m) => m,
        Err(e) => return error(e),
    };
    match shared::remove_member(&ctx, id, &login).await {
        Ok(()) => {
            let detail = login.trim().to_lowercase();
            log_action_detail(&services, &session.email, "remove_shared_member", &mailbox.login, Some(detail)).await;
            (StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))).into_response()
        }
        Err(e) => error(e),
    }
}

/// `GET /api/admin/shared-mailboxes/{id}/activity`: the mailbox's own
/// activity log, newest first (who sent what, who was added; its
/// connected accounts' fetching).
pub async fn activity(services: AppServices, Path(id): Path<i64>) -> Response {
    let ctx = Ctx::from_app(&services);
    let mailbox = match shared::get_active(&ctx, id).await {
        Ok(m) => m,
        Err(e) => return error(e),
    };
    let filter = db::activity_log::Filter { limit: 50, ..Default::default() };
    let page = db::pool::with_user_db(&services.db_pool_manager, &mailbox.user_hash, move |c| db::activity_log::list(c, &filter)).await;
    match page {
        Ok(page) => (StatusCode::OK, Json(page)).into_response(),
        Err(e) => error(SharedError::Db(e)),
    }
}

#[derive(Deserialize)]
pub struct ActingQuery {
    mailbox: Option<i64>,
}

/// In front of the connected-account routes under administration: the
/// request acts as the mailbox `?mailbox=<id>` (its data, its login), for an
/// administrator the outer layers let through. What it changes goes to the
/// administrators' log and the mailbox's activity log, and the members'
/// identities follow (an account that sends was added or removed).
pub async fn act_as_mailbox(services: AppServices, Query(q): Query<ActingQuery>, mut req: Request, next: Next) -> Response {
    let Some(id) = q.mailbox else {
        return json_error(StatusCode::BAD_REQUEST, codes::SHARED_MAILBOX_NOT_FOUND, "Which shared mailbox (?mailbox=)");
    };
    let Some(session) = req.extensions().get::<SessionState>().cloned() else {
        return json_error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "Invalid or expired session");
    };
    let ctx = Ctx::from_app(&services);
    let mailbox = match shared::get_active(&ctx, id).await {
        Ok(m) => m,
        Err(e) => return error(e),
    };
    let Some(password) = shared::owner_password(&mailbox) else {
        tracing::error!(mailbox = %mailbox.login, "Shared mailbox: the owner's password cannot be read (shared_mailbox.key changed?)");
        return error(SharedError::Db("owner password unreadable".into()));
    };
    // The mailbox's own data (its accounts, identities), made at first use.
    let (data_dir, hash) = (services.config.data_dir.clone(), mailbox.user_hash.clone());
    let provisioned = tokio::task::spawn_blocking(move || crate::auth::user_data::provision_user_data(&data_dir, &hash)).await;
    if !matches!(provisioned, Ok(Ok(_))) {
        tracing::error!(mailbox = %mailbox.login, "Shared mailbox: its data directory could not be made");
        return error(SharedError::Db("data directory".into()));
    }
    let admin = session.email.clone();
    let mut acting = session;
    acting.user_hash = mailbox.user_hash.clone();
    acting.email = mailbox.login.clone();
    acting.password = password;
    req.extensions_mut().insert(acting);
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let resp = next.run(req).await;
    if method != axum::http::Method::GET && resp.status().is_success() {
        let what = format!("{method} {}", path.rsplit_once("/fetch-accounts").map(|(_, p)| format!("accounts{p}")).unwrap_or(path.clone()));
        log_action_detail(&services, &admin, "shared_mailbox_accounts", &mailbox.login, Some(what.clone())).await;
        shared::record(&services.db_pool_manager, &mailbox.user_hash, &admin, shared::activity::MEMBER, &format!("{admin}: {what}")).await;
        shared::sync_members(&ctx, id).await;
    }
    resp
}

/// The routes, inside administration's layers (`routes::admin::routes`).
pub(crate) fn admin_routes() -> crate::routes::Routes {
    use axum::middleware;
    use axum::routing::{get, post, put};

    use crate::routes::Routes;

    let accounts = super::fetch_accounts::account_routes()
        .layer(middleware::from_fn(act_as_mailbox))
        .demo_hidden_all();
    Routes::new()
        .route("/shared-mailboxes", get(list).post(create))
        .demo_hidden()
        .route("/shared-mailboxes/{id}", put(rename))
        .demo_hidden()
        .route("/shared-mailboxes/{id}/delete", post(delete_mailbox))
        .demo_hidden()
        .route("/shared-mailboxes/{id}/members/{login}", put(set_member).delete(remove_member))
        .demo_hidden()
        .route("/shared-mailboxes/{id}/activity", get(activity))
        .demo_hidden()
        .nest("/shared-mailbox-accounts", accounts)
}
