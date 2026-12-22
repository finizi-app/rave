use std::sync::Arc;

use axum::extract::Path;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use crate::auth::session::SessionState;
use crate::db;
use crate::error::{codes, imap_error_code, AppError};
use crate::imap::error::ImapError;
use crate::folder_cipher::FolderId;
use crate::imap::client::{ImapClient, ImapCredentials};

// ---------------------------------------------------------------------------
// Request / Response types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct CreateFolderRequest {
    pub name: String,
}

#[derive(Deserialize)]
pub struct RenameFolderRequest {
    pub new_name: String,
}

#[derive(Deserialize)]
pub struct SubscribeRequest {
    pub subscribed: bool,
}

#[derive(Serialize)]
struct MessageResponse {
    status: &'static str,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Folder names that must not be renamed or deleted.
const SYSTEM_FOLDERS: &[&str] = &["INBOX", "Sent", "Drafts", "Trash", "Junk", "Spam"];

/// Returns `true` if the folder is a system folder (case-insensitive).
fn is_system_folder(name: &str) -> bool {
    SYSTEM_FOLDERS
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name))
}

/// A failed IMAP create/rename/delete, with a code for the client: the
/// folder exists already, a connection failure, a full mailbox, or `failed`
/// with the server's reply as the detail.
fn folder_error(op: &str, failed: &'static str, e: ImapError) -> AppError {
    let text = e.to_string();
    let err = AppError::InternalError(format!("IMAP {op} failed: {text}"));
    let upper = text.to_ascii_uppercase();
    if upper.contains("ALREADYEXISTS") || upper.contains("ALREADY EXISTS") {
        return err.with_code(codes::FOLDER_EXISTS);
    }
    let code = imap_error_code(&e, failed);
    if code != failed {
        return err.with_code(code);
    }
    let reply = match e {
        ImapError::ProtocolError(msg) => msg,
        other => other.to_string(),
    };
    err.with_code(failed).with_detail(reply)
}

/// Validates a folder name. Returns `Ok(())` if valid, or an `AppError::BadRequest`.
fn validate_folder_name(name: &str) -> Result<(), AppError> {
    if name.trim().is_empty() {
        return Err(AppError::BadRequest("Folder name cannot be empty".to_string()).with_code(codes::FOLDER_NAME_EMPTY));
    }
    if name.len() > 255 {
        return Err(AppError::BadRequest(
            "Folder name must be 255 characters or fewer".to_string(),
        )
        .with_code(codes::FOLDER_NAME_TOO_LONG));
    }
    if name.contains('{') || name.contains('}') || name.contains('*') || name.contains('%') {
        return Err(AppError::BadRequest(
            "Folder name contains invalid characters".to_string(),
        )
        .with_code(codes::FOLDER_NAME_INVALID));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(AppError::BadRequest(
            "Folder name contains invalid characters".to_string(),
        )
        .with_code(codes::FOLDER_NAME_INVALID));
    }
    Ok(())
}

/// A new name for a folder of the user's own is never `shared`, at the top or
/// as the parent of others, outside the shared mailboxes, where Rave's mail
/// server has them: their namespace (`shared/`) would hide it.
fn refuse_reserved(name: &str) -> Result<(), AppError> {
    let managed = crate::shared_mailbox::global().is_some_and(|c| c.doveadm.is_some());
    if managed && is_reserved(name) {
        return Err(AppError::BadRequest("The name shared is kept for shared mailboxes".into()).with_code(codes::FOLDER_NAME_RESERVED));
    }
    Ok(())
}

fn is_reserved(name: &str) -> bool {
    use crate::shared_mailbox as shared;
    name.split('/').next() == Some(shared::names::PREFIX.trim_end_matches('/')) && shared::root_of(name).is_none()
}

/// Build IMAP credentials from the session and app configuration.
fn build_creds(session: &SessionState) -> ImapCredentials {
    session.imap_creds()
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /api/folders` -- create a new IMAP folder.
pub async fn create_folder(
    Extension(session): Extension<SessionState>,
    Extension(imap_client): Extension<Arc<dyn ImapClient>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<CreateFolderRequest>,
) -> Result<Response, AppError> {
    validate_folder_name(&body.name)?;
    refuse_reserved(&body.name)?;

    let creds = build_creds(&session);

    if !create_shared_top_folder(&session, &body.name).await? {
        // Create the folder on the IMAP server (also subscribes).
        imap_client
            .create_folder(&creds, &body.name)
            .await
            .map_err(|e| folder_error("create_folder", codes::FOLDER_CREATE_FAILED, e))?;
    }

    // Cache the new folder locally.
    db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::folders::insert_folder_if_new(conn, &body.name, None, "")
    })
    .await
    .map_err(|e| AppError::InternalError(format!("Database error: {e}")))?;

    Ok(Json(MessageResponse { status: "created" }).into_response())
}

/// A folder in a shared mailbox: only for members who may send, and one at
/// the mailbox's top is made as the mailbox (members cannot make those
/// themselves). `true` when it was made here; `false` for any other folder,
/// which the member's own session creates.
async fn create_shared_top_folder(session: &SessionState, name: &str) -> Result<bool, AppError> {
    use crate::shared_mailbox as shared;
    let Some(root) = shared::root_of(name) else { return Ok(false) };
    let ctx = shared::global().ok_or_else(|| AppError::NotFound("Folder not found".into()))?;
    let role = shared::may_use(&ctx.users.server_db, &session.email, name).await.map_err(AppError::InternalError)?;
    match role {
        None => return Err(AppError::NotFound("Folder not found".into())),
        Some(role) if !role.may_send() => {
            return Err(shared::forbidden(codes::SHARED_MAILBOX_READ_ONLY, "You can only read this shared mailbox"));
        }
        Some(_) => {}
    }
    let Some(owner_folder) = root.owner_folder(name) else { return Err(AppError::BadRequest("Invalid folder name".into()).with_code(codes::FOLDER_NAME_INVALID)) };
    if owner_folder.contains('/') || root.kind_of(name).is_some() {
        return Ok(false);
    }
    let mailbox = shared::get_active(ctx, root.mailbox_id).await.map_err(|_| AppError::NotFound("Folder not found".into()))?;
    shared::create_top_folder(ctx, &mailbox, &owner_folder)
        .await
        .map_err(|e| AppError::InternalError(format!("shared mailbox folder: {e}")).with_code(codes::FOLDER_CREATE_FAILED))?;
    Ok(true)
}

/// A shared mailbox's own folders (its Inbox, Sent, ...) stay; a read-only
/// member changes none.
async fn check_shared_change(session: &SessionState, name: &str) -> Result<(), AppError> {
    use crate::shared_mailbox as shared;
    let Some(root) = shared::root_of(name) else { return Ok(()) };
    if root.kind_of(name).is_some() {
        return Err(AppError::BadRequest(format!("Cannot change system folder '{name}'")).with_code(codes::FOLDER_SYSTEM));
    }
    let ctx = shared::global().ok_or_else(|| AppError::NotFound("Folder not found".into()))?;
    match shared::may_use(&ctx.users.server_db, &session.email, name).await.map_err(AppError::InternalError)? {
        None => Err(AppError::NotFound("Folder not found".into())),
        Some(role) if !role.may_send() => Err(shared::forbidden(codes::SHARED_MAILBOX_READ_ONLY, "You can only read this shared mailbox")),
        Some(_) => Ok(()),
    }
}

/// `PATCH /api/folders/:folder_id` -- rename an existing folder.
pub async fn rename_folder(
    Extension(session): Extension<SessionState>,
    Extension(imap_client): Extension<Arc<dyn ImapClient>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(folder_id): Path<FolderId>,
    Json(body): Json<RenameFolderRequest>,
) -> Result<Response, AppError> {
    let name = super::messages::folder_for(&session, &folder_id)?;
    check_shared_change(&session, &name).await?;

    if is_system_folder(&name) {
        return Err(AppError::BadRequest(format!(
            "Cannot rename system folder '{name}'"
        ))
        .with_code(codes::FOLDER_SYSTEM));
    }

    validate_folder_name(&body.new_name)?;
    refuse_reserved(&body.new_name)?;
    // Into a shared mailbox: a change to it too.
    check_shared_change(&session, &body.new_name).await?;

    let creds = build_creds(&session);

    imap_client
        .rename_folder(&creds, &name, &body.new_name)
        .await
        .map_err(|e| folder_error("rename_folder", codes::FOLDER_RENAME_FAILED, e))?;

    // Update the local cache.
    db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::folders::rename_folder_in_cache(conn, &name, &body.new_name)
    })
    .await
    .map_err(|e| AppError::InternalError(format!("Database error: {e}")))?;

    Ok(Json(MessageResponse { status: "renamed" }).into_response())
}

/// `DELETE /api/folders/:folder_id` -- delete a folder.
pub async fn delete_folder(
    Extension(session): Extension<SessionState>,
    Extension(imap_client): Extension<Arc<dyn ImapClient>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(folder_id): Path<FolderId>,
) -> Result<Response, AppError> {
    let name = super::messages::folder_for(&session, &folder_id)?;
    check_shared_change(&session, &name).await?;

    if is_system_folder(&name) {
        return Err(AppError::BadRequest(format!(
            "Cannot delete system folder '{name}'"
        ))
        .with_code(codes::FOLDER_SYSTEM));
    }

    let creds = build_creds(&session);

    imap_client
        .delete_folder(&creds, &name)
        .await
        .map_err(|e| folder_error("delete_folder", codes::FOLDER_DELETE_FAILED, e))?;

    // Remove from local cache. Fetched mail in it was deleted on purpose
    // (cleanup at the other account may then trash its copy there).
    db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        let tx = db::write_tx(conn).map_err(|e| e.to_string())?;
        db::fetch_accounts::record_deleted(&tx, &name, None, db::fetch_accounts::origin::USER, crate::body_cache::now())?;
        db::folders::delete_folder_and_messages(&tx, &name)?;
        tx.commit().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| AppError::InternalError(format!("Database error: {e}")))?;

    Ok(Json(MessageResponse { status: "deleted" }).into_response())
}

/// `PATCH /api/folders/:folder_id/subscribe` -- toggle folder subscription.
pub async fn subscribe_folder(
    Extension(session): Extension<SessionState>,
    Extension(imap_client): Extension<Arc<dyn ImapClient>>,
    Path(folder_id): Path<FolderId>,
    Json(body): Json<SubscribeRequest>,
) -> Result<Response, AppError> {
    let name = super::messages::folder_for(&session, &folder_id)?;
    let creds = build_creds(&session);

    imap_client
        .subscribe_folder(&creds, &name, body.subscribed)
        .await
        .map_err(|e| AppError::InternalError(format!("IMAP subscribe_folder failed: {e}")))?;

    Ok(Json(MessageResponse {
        status: if body.subscribed {
            "subscribed"
        } else {
            "unsubscribed"
        },
    })
    .into_response())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_system_folder() {
        assert!(is_system_folder("INBOX"));
        assert!(is_system_folder("inbox"));
        assert!(is_system_folder("Sent"));
        assert!(is_system_folder("Drafts"));
        assert!(is_system_folder("Trash"));
        assert!(is_system_folder("Junk"));
        assert!(is_system_folder("Spam"));
        assert!(!is_system_folder("Archive"));
        assert!(!is_system_folder("MyFolder"));
    }

    #[test]
    fn test_validate_folder_name_ok() {
        assert!(validate_folder_name("MyFolder").is_ok());
        assert!(validate_folder_name("Projects/2024").is_ok());
    }

    #[test]
    fn test_validate_folder_name_empty() {
        assert!(validate_folder_name("").is_err());
        assert!(validate_folder_name("   ").is_err());
    }

    #[test]
    fn test_validate_folder_name_too_long() {
        let long = "a".repeat(256);
        assert!(validate_folder_name(&long).is_err());
    }

    #[test]
    fn test_validate_folder_name_invalid_chars() {
        assert!(validate_folder_name("test{folder").is_err());
        assert!(validate_folder_name("test}folder").is_err());
        assert!(validate_folder_name("test*folder").is_err());
        assert!(validate_folder_name("test%folder").is_err());
    }

    #[test]
    fn folder_name_errors_have_codes() {
        assert_eq!(validate_folder_name(" ").unwrap_err().error_code(), "FOLDER_NAME_EMPTY");
        assert_eq!(validate_folder_name(&"a".repeat(256)).unwrap_err().error_code(), "FOLDER_NAME_TOO_LONG");
        assert_eq!(validate_folder_name("a*b").unwrap_err().error_code(), "FOLDER_NAME_INVALID");
        assert_eq!(validate_folder_name("a\u{7}b").unwrap_err().error_code(), "FOLDER_NAME_INVALID");
    }

    #[test]
    fn imap_folder_failures_have_codes() {
        let exists = folder_error("create_folder", codes::FOLDER_CREATE_FAILED, ImapError::ProtocolError("NO [ALREADYEXISTS] Mailbox already exists".into()));
        assert_eq!(exists.error_code(), "FOLDER_EXISTS");
        let full = folder_error("create_folder", codes::FOLDER_CREATE_FAILED, ImapError::ProtocolError("NO [OVERQUOTA] Quota exceeded".into()));
        assert_eq!(full.error_code(), "QUOTA_EXCEEDED");
        let down = folder_error("rename_folder", codes::FOLDER_RENAME_FAILED, ImapError::ConnectionFailed(crate::error::ConnectError::Unreachable));
        assert_eq!(down.error_code(), "SERVER_UNREACHABLE");
        let other = folder_error("rename_folder", codes::FOLDER_RENAME_FAILED, ImapError::ProtocolError("NO Permission denied".into()));
        assert_eq!(other.error_code(), "FOLDER_RENAME_FAILED");
        assert!(matches!(other, AppError::Coded { detail: Some(ref d), .. } if d == "NO Permission denied"));
        assert_eq!(other.status_code(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// A subfolder is just its full name (parent, delimiter, name): the route
    /// passes it to the server as given and caches it, for `/` and `.` servers.
    #[tokio::test]
    async fn create_folder_takes_a_full_subfolder_name() {
        use crate::imap::client::mock::MockImapClient;

        let tmp = tempfile::TempDir::new().unwrap();
        let data_dir = tmp.path().to_str().unwrap();
        let session = SessionState {
            account_id: "acc-1".to_string(),
            email: "alice@example.com".to_string(),
            password: crate::test_support::FAKE_PASSWORD.to_string(),
            user_hash: crate::auth::user_data::hash_email("alice@example.com"),
            imap_host: "imap.example.com".to_string(),
            imap_port: 993,
            imap_tls: true,
            smtp_host: "smtp.example.com".to_string(),
            smtp_port: 587,
            smtp_tls: true,
            created_at: chrono::Utc::now().timestamp_millis(),
            last_accessed: std::time::Instant::now(),
            timeout_override: None,
            folder_key: [0u8; 32],
            auth_method: Default::default(),
            sid: None,
            local_step_up: None,
        };
        crate::auth::user_data::provision_user_data(data_dir, &session.user_hash).unwrap();
        let pool = Arc::new(db::pool::DbPoolManager::new(
            data_dir.to_string(),
            4,
            std::time::Duration::from_secs(600),
            500,
        ));
        let mock = Arc::new(MockImapClient::new());
        let imap: Arc<dyn ImapClient> = mock.clone();

        // "Kvitton/Årsvis" under Projects, and Work under INBOX on a "." server.
        for name in ["Projects/Kvitton/&AMU-rsvis", "INBOX.Work"] {
            let response = create_folder(
                Extension(session.clone()),
                Extension(imap.clone()),
                Extension(pool.clone()),
                Json(CreateFolderRequest { name: name.to_string() }),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
        }

        assert_eq!(
            *mock.created_folders.lock().unwrap(),
            vec!["Projects/Kvitton/&AMU-rsvis".to_string(), "INBOX.Work".to_string()]
        );
        let cached = db::pool::with_user_db(&pool, &session.user_hash, |conn| {
            Ok((
                db::folders::get_folder(conn, "Projects/Kvitton/&AMU-rsvis")?.is_some(),
                db::folders::get_folder(conn, "INBOX.Work")?.is_some(),
            ))
        })
        .await
        .unwrap();
        assert_eq!(cached, (true, true));
    }
}

#[cfg(test)]
mod reserved_tests {
    use super::is_reserved;

    #[test]
    fn shared_at_the_top_is_kept_for_the_shared_mailboxes() {
        crate::shared_mailbox::names::note_owner("fm-team@example.com", 9401, "Team");
        assert!(is_reserved("shared"));
        assert!(is_reserved("shared/Projects"));
        assert!(!is_reserved("shared/fm-team@example.com/Projects"), "a shared mailbox's own folder");
        assert!(!is_reserved("Shared"));
        assert!(!is_reserved("Work/shared"));
        assert!(!is_reserved("sharedstuff"));
    }
}
