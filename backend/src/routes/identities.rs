use std::sync::Arc;

use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};

use crate::auth::session::SessionState;
use crate::db;
use crate::db::identities::{CreateIdentity, UpdateIdentity};
use crate::error::AppError;

/// `GET /api/identities` — list all sender identities.
pub async fn list_identities_handler(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let (identities, smtp) = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
        Ok((db::identities::list_identities(conn)?, crate::smtp::identity::all(conn)?))
    })
    .await
    .map_err(AppError::InternalError)?;

    let identities = super::identity_smtp::with_smtp(identities, &smtp);
    Ok(Json(serde_json::json!({ "identities": identities })).into_response())
}

/// `GET /api/identities/:id` — get a single identity.
pub async fn get_identity_handler(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let identity = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::identities::get_identity(conn, id)
    })
    .await
    .map_err(AppError::InternalError)?;

    match identity {
        Some(i) => Ok(Json(i).into_response()),
        None => Err(AppError::NotFound("Identity not found".to_string())),
    }
}

/// What `POST /api/identities` takes: the identity, and optionally the
/// connected account it belongs to and its Reply-To.
#[derive(serde::Deserialize)]
pub struct CreateInput {
    #[serde(flatten)]
    data: CreateIdentity,
    #[serde(default)]
    account_id: Option<i64>,
    #[serde(default)]
    reply_to: String,
}

/// `POST /api/identities` — create a new identity.
pub async fn create_identity_handler(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(input): Json<CreateInput>,
) -> Result<Response, AppError> {
    let CreateInput { data, account_id, reply_to } = input;
    if data.email.trim().is_empty() {
        return Err(AppError::BadRequest("Email is required".to_string()).with_code(crate::error::codes::EMAIL_REQUIRED));
    }

    let identity = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        if let Some(id) = account_id
            && db::fetch_accounts::get_account(conn, id)?.is_none()
        {
            return Err("No such account".to_string());
        }
        // One identity per address: a second one would make it a guess which
        // one's route and signature a send uses.
        if db::identities::email_taken(conn, &data.email, None)? {
            return Ok(None);
        }
        let identity = db::identities::create_identity_with(conn, &data, account_id, &reply_to)?;
        reclassify_for(conn, identity.id)?;
        if let Some(account) = account_id {
            inherit_account_route(conn, identity.id, account)?;
        }
        Ok(Some(identity))
    })
    .await
    .map_err(AppError::InternalError)?;
    if identity.as_ref().is_some_and(|i| i.account_id.is_some()) {
        crate::realtime::sync::restart_source_backfill(&session.user_hash);
    }

    match identity {
        Some(identity) => Ok((axum::http::StatusCode::CREATED, Json(identity)).into_response()),
        None => Err(email_exists()),
    }
}

/// A new address of a connected account that sends (*Send* on), or one moved
/// to it without a route of its own, goes out the same way as the account's
/// other addresses: through the account's own login, so it needs no settings
/// of its own.
fn inherit_account_route(conn: &rusqlite::Connection, identity_id: i64, account_id: i64) -> Result<(), String> {
    let sibling = db::identities::account_identity_routes(conn, account_id)?
        .into_iter()
        .find(|(id, _, route)| *id != identity_id && matches!(route, Some((mode, via, _)) if mode == "account" && *via == Some(account_id)));
    let Some((sibling, _, _)) = sibling else { return Ok(()) };
    let Some(settings) = crate::smtp::identity::get(conn, sibling)? else { return Ok(()) };
    crate::smtp::identity::set(conn, identity_id, Some(&crate::smtp::identity::Settings { identity_id, ..settings }))
}

/// An identity with this address already exists (case-insensitive).
fn shared_mailbox_identity() -> AppError {
    AppError::BadRequest("A shared mailbox's address goes with the membership".to_string())
        .with_code(crate::error::codes::IDENTITY_SHARED_MAILBOX)
}

fn email_exists() -> AppError {
    AppError::BadRequest("An identity with this address already exists".to_string())
        .with_code(crate::error::codes::IDENTITY_EMAIL_EXISTS)
}

/// An identity of a connected account got, changed or lost its address: the
/// inbox mail classified by recipient is classified again
/// (`fetch::source`). True when the identity belongs to an account (the
/// caller then restarts the backfill).
fn reclassify_for(conn: &rusqlite::Connection, identity_id: i64) -> Result<bool, String> {
    match crate::fetch::source::identity_account(conn, identity_id)? {
        Some(account) => crate::fetch::source::reclassify(conn, &[&account]).map(|_| true),
        None => Ok(false),
    }
}

/// What `PUT /api/identities/:id` takes: the changed fields, and optionally
/// where the address's mail arrives (`account_id`: a connected account, or
/// null for the mailbox), which moves it to that account's card.
#[derive(serde::Deserialize)]
pub struct UpdateInput {
    #[serde(flatten)]
    data: UpdateIdentity,
    #[serde(default, deserialize_with = "present")]
    account_id: Option<Option<i64>>,
}

/// A field that is present, even as null, is `Some`; a missing one stays `None` (default).
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<i64>>, D::Error> {
    serde::Deserialize::deserialize(d).map(Some)
}

/// Why an update was refused (other than a missing identity).
enum Refused {
    EmailExists,
    NoAccount,
    OwnAddress,
    SharedMailbox,
}

/// `PUT /api/identities/:id` — update an identity.
pub async fn update_identity_handler(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    Json(input): Json<UpdateInput>,
) -> Result<Response, AppError> {
    let UpdateInput { data, account_id } = input;
    let identity = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        if let Some(email) = data.email.as_deref()
            && db::identities::email_taken(conn, email, Some(id))?
        {
            return Ok(Err(Refused::EmailExists));
        }
        let Some(before) = db::identities::get_identity(conn, id)? else { return Ok(Ok((None, false))) };
        // A shared mailbox's address is the server's to keep: name,
        // signature and Reply-To are the member's, the address is not.
        if before.shared_mailbox_id.is_some()
            && (data.email.as_deref().is_some_and(|e| !e.trim().eq_ignore_ascii_case(before.email.trim())) || account_id.is_some())
        {
            return Ok(Err(Refused::SharedMailbox));
        }
        // A connected account's own address is the account's: it is not
        // changed here (renamed, it would no longer be guarded as the
        // account's and could be deleted on its own).
        if data.email.as_deref().is_some_and(|e| !e.trim().eq_ignore_ascii_case(before.email.trim())) && db::identities::is_account_own_address(conn, id)? {
            return Ok(Err(Refused::OwnAddress));
        }
        let moving = account_id.filter(|to| *to != before.account_id);
        if let Some(to) = moving {
            if let Some(to) = to
                && db::fetch_accounts::get_account(conn, to)?.is_none()
            {
                return Ok(Err(Refused::NoAccount));
            }
            // A connected account's own address stays with it.
            if let Some(from) = before.account_id
                && db::fetch_accounts::get_account(conn, from)?.is_some_and(|a| a.username.eq_ignore_ascii_case(&before.email))
            {
                return Ok(Err(Refused::OwnAddress));
            }
        }
        let mut identity = db::identities::update_identity(conn, id, &data)?;
        if let Some(to) = moving {
            db::identities::set_account(conn, id, to)?;
            if let Some(to) = to
                && crate::smtp::identity::get(conn, id)?.is_none()
            {
                inherit_account_route(conn, id, to)?;
            }
            identity = db::identities::get_identity(conn, id)?;
        }
        // The inbox by account goes by which account an address belongs to:
        // a changed address, or one that joined or left an account, classifies
        // the inbox again (the old account counts too when it was moved away).
        let reset = if moving.is_some() && before.account_id.is_some() {
            crate::fetch::source::reclassify(conn, &[])?;
            true
        } else {
            (data.email.is_some() || moving.is_some()) && reclassify_for(conn, id)?
        };
        Ok(Ok((identity, reset)))
    })
    .await
    .map_err(AppError::InternalError)?;
    let identity = identity.map(|(identity, reset)| {
        if reset {
            crate::realtime::sync::restart_source_backfill(&session.user_hash);
        }
        identity
    });

    match identity {
        Err(Refused::EmailExists) => Err(email_exists()),
        Err(Refused::NoAccount) => Err(AppError::BadRequest("No such account".to_string())),
        Err(Refused::SharedMailbox) => Err(shared_mailbox_identity()),
        Err(Refused::OwnAddress) => Err(AppError::BadRequest("A connected account's own address stays with the account".to_string())
            .with_code(crate::error::codes::IDENTITY_ACCOUNT_ADDRESS)),
        Ok(Some(identity)) => Ok(Json(identity).into_response()),
        Ok(None) => Err(AppError::NotFound("Identity not found".to_string())),
    }
}

/// `DELETE /api/identities/:id` — delete an identity.
pub async fn delete_identity_handler(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let outcome = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        // The default identity stays (another is made the default first).
        if db::identities::get_identity(conn, id)?.is_some_and(|i| i.is_default) {
            return Ok(Err(crate::error::codes::IDENTITY_DEFAULT));
        }
        // A connected account's own address goes only with the account.
        if db::identities::is_account_own_address(conn, id)? {
            return Ok(Err(crate::error::codes::IDENTITY_ACCOUNT_ADDRESS));
        }
        // A shared mailbox's goes when the membership does.
        if db::identities::shared_mailbox_of(conn, id).map_err(|e| e.to_string())?.is_some() {
            return Ok(Err(crate::error::codes::IDENTITY_SHARED_MAILBOX));
        }
        let account = crate::fetch::source::identity_account(conn, id)?;
        let deleted = db::identities::delete_identity(conn, id)?;
        if deleted && let Some(account) = &account {
            crate::fetch::source::reclassify(conn, &[account])?;
        }
        Ok(Ok((deleted, account)))
    })
    .await
    .map_err(AppError::InternalError)?;
    let (deleted, account) = match outcome {
        Ok(done) => done,
        Err(code) if code == crate::error::codes::IDENTITY_DEFAULT => {
            return Err(AppError::BadRequest("The default identity cannot be deleted; make another one the default first".to_string()).with_code(code));
        }
        Err(code) if code == crate::error::codes::IDENTITY_SHARED_MAILBOX => return Err(shared_mailbox_identity()),
        Err(code) => return Err(AppError::BadRequest("A connected account's own address is removed with the account".to_string()).with_code(code)),
    };
    if deleted && account.is_some() {
        crate::realtime::sync::restart_source_backfill(&session.user_hash);
    }

    if deleted {
        Ok(Json(serde_json::json!({ "status": "deleted" })).into_response())
    } else {
        Err(AppError::NotFound("Identity not found".to_string()))
    }
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::get;

    Routes::new()
        .route(
            "/identities",
            get(list_identities_handler).post(create_identity_handler),
        )
        .route(
            "/identities/{id}",
            get(get_identity_handler)
                .put(update_identity_handler)
                .delete(delete_identity_handler),
        )
        .demo(Method::PUT, Demo::Write)
        .authed()
}
