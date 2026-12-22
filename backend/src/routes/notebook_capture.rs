//! Notes made from the rest of Rave (`crate::notebook::capture`), under
//! `/api/notebook` with the Notes switch and session as the other notebook
//! routes:
//!
//! - `POST /inbox?name=`: the Inbox note (made when missing), where captured
//!   notes land;
//! - `POST /from-mail`: a mail saved as a new note in the Inbox, or added at
//!   the end of a note, converted on the server (so agents can do the same);
//! - `POST /mail-link`: where the mail a note's `mid:` link names is now.

use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use super::AppServices;
use super::notebook::{NoteDetail, detail, notebook_error, publish, run};
use crate::auth::session::SessionState;
use crate::error::AppError;
use crate::files::ingest::{Ingest, IngestError};
use crate::files::store::StageError;
use crate::folder_cipher::{FolderCipher, FolderId};
use crate::notebook::capture::{self, MailAttachment, MailLabels, MailOptions};
use crate::notebook::db::{self as ndb, NotebookError};

/// The mail a `mid:` link names is not in the mail cache.
pub const MAIL_GONE: &str = "NOTEBOOK_MAIL_GONE";

fn by(headers: &HeaderMap) -> String {
    match headers.get("x-rave-client").and_then(|v| v.to_str().ok()) {
        Some("android") => "android".into(),
        _ => "web".into(),
    }
}

/// A name the web sends in the user's language, cut to a title's length;
/// `fallback` when empty.
fn name_or(name: Option<&str>, fallback: &str) -> String {
    name.map(|n| n.trim().chars().take(100).collect::<String>()).filter(|n| !n.is_empty()).unwrap_or_else(|| fallback.to_string())
}

#[derive(Debug, Deserialize, Default)]
pub struct InboxQuery {
    /// The Inbox's title when it is made (the user's language).
    pub name: Option<String>,
}

/// The Inbox (the web's and agents' way): its id, and whether it was made.
pub(crate) async fn inbox_id(services: &AppServices, session: &SessionState, name: Option<&str>, by: String) -> Result<(String, bool), AppError> {
    let title = name_or(name, capture::INBOX);
    let (id, made) = run(services, session, move |c| capture::inbox(c, &title, &by, crate::notebook::now())).await?;
    if made {
        publish(services, session, vec![id.clone()]).await;
    }
    Ok((id, made))
}

/// `POST /api/notebook/inbox?name=`: the Inbox, 201 when it was made now.
pub async fn inbox(Extension(session): Extension<SessionState>, services: AppServices, Query(q): Query<InboxQuery>, headers: HeaderMap) -> Result<Response, AppError> {
    let (id, made) = inbox_id(&services, &session, q.name.as_deref(), by(&headers)).await?;
    let d = run(&services, &session, move |c| detail(c, ndb::get(c, &id)?)).await?;
    Ok((if made { StatusCode::CREATED } else { StatusCode::OK }, Json(d)).into_response())
}

/// The words of the header a mail gets in a note (the user's language;
/// English when absent).
#[derive(Debug, Deserialize, Default)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct NoteMailLabels {
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub from: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub date: Option<String>,
    /// The link back to the mail.
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub open: Option<String>,
    /// The title of a mail without a subject.
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub untitled: Option<String>,
    /// The Inbox's title when it is made.
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub inbox: Option<String>,
}

/// `POST /api/notebook/from-mail`.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct NoteFromMailBody {
    pub folder_id: FolderId,
    pub uid: u32,
    /// Add the mail at the end of this note; absent: a new note in the Inbox.
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub note_id: Option<String>,
    /// Also the mail's attached files (its own pictures always come along).
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub attachments: Option<bool>,
    /// Minutes east of UTC for the mail's time (the browser's); absent: as the mail says.
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub utc_offset: Option<i32>,
    #[serde(default)]
    #[cfg_attr(feature = "ts-export", ts(optional))]
    pub labels: Option<NoteMailLabels>,
}

fn labels(l: &NoteMailLabels) -> MailLabels {
    let d = MailLabels::default();
    MailLabels {
        from: name_or(l.from.as_deref(), &d.from),
        date: name_or(l.date.as_deref(), &d.date),
        open: name_or(l.open.as_deref(), &d.open),
        untitled: name_or(l.untitled.as_deref(), &d.untitled),
    }
}

/// A part of a mail that could not be kept, as the API says it.
fn part_error(e: IngestError<NotebookError>) -> AppError {
    match e {
        IngestError::Stage(StageError::TooLarge) => notebook_error(NotebookError::TooLarge),
        IngestError::Stage(StageError::OverQuota) => notebook_error(NotebookError::OverQuota),
        IngestError::Stage(StageError::Body(e) | StageError::Io(e)) => AppError::InternalError(format!("Notes: could not store a part of the mail: {e}")),
        IngestError::Place(e) => AppError::InternalError(format!("Notes: {e}")),
        IngestError::Internal(e) => AppError::InternalError(e),
        IngestError::Refused(e) => notebook_error(e),
    }
}

/// A mail as a new note in the Inbox, or added to `note_id`; answers the
/// note and whether it is new.
pub(crate) async fn note_from_mail(services: &AppServices, session: &SessionState, body: NoteFromMailBody, by: String) -> Result<(NoteDetail, bool), AppError> {
    let folder = FolderCipher::new(&session.folder_key).decrypt(&body.folder_id)?;
    crate::routes::messages::may_read(session, &folder)?;
    let target = match body.note_id.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(id) if crate::notebook::valid_id(id) => Some(id.to_string()),
        Some(_) => return Err(notebook_error(NotebookError::NotFound)),
        None => None,
    };
    // A note to add to must be there before the mail is fetched.
    if let Some(id) = target.clone() {
        run(services, session, move |c| ndb::get_live(c, &id).map(|_| ())).await?;
    }
    let mail = services.imap_client.fetch_body(&session.imap_creds(), &folder, body.uid).await.map_err(|e| match e {
        crate::imap::client::ImapError::MessageNotFound { .. } => AppError::NotFound("The email is no longer there".into()),
        other => AppError::ServiceUnavailable(format!("IMAP error: {other}")),
    })?;
    let atts: Vec<MailAttachment> = mail
        .attachments
        .iter()
        .map(|a| MailAttachment { name: a.filename.as_deref(), mime: &a.content_type, content_id: a.content_id.as_deref(), data: &a.data })
        .collect();
    let given = body.labels.unwrap_or_default();
    let opts = MailOptions { files: body.attachments.unwrap_or(false), utc_offset: body.utc_offset, labels: labels(&given) };
    let note = capture::mail_note(
        &capture::Mail { raw_headers: &mail.raw_headers, html: mail.text_html.as_deref(), text: mail.text_plain.as_deref(), attachments: &atts },
        &opts,
    );
    let text = if target.is_some() { note.as_section() } else { note.as_note() };
    if text.len() > crate::notebook::MAX_BODY {
        return Err(notebook_error(NotebookError::TooLarge));
    }

    // The parts' bytes are staged first, placed under the user's lock, and
    // their rows written in the same transaction as the text.
    let mut ingest = None;
    let mut staged = Vec::new();
    let mut quota = None;
    if !note.parts.is_empty() {
        let store = crate::routes::files::store_for(services, session).await?;
        store.ensure_root().await.map_err(|_| crate::routes::files::storage_unavailable())?;
        quota = crate::routes::files::quota(services, session).await?;
        let max = crate::files::max_upload_bytes(&services.config);
        let ing = ingest.insert(Ingest::begin(services.db_pool_manager.clone(), &session.user_hash, store, quota, max).ok_or_else(|| {
            AppError::Status { status: StatusCode::TOO_MANY_REQUESTS, code: "FILES_TOO_MANY_UPLOADS", message: "Too many uploads at once".into() }.with_code("FILES_TOO_MANY_UPLOADS")
        })?);
        // What the quota leaves before the first part.
        let room = ing.room().await.map_err(part_error)?;
        for p in &note.parts {
            staged.push(ing.stage_bytes_in(p.data.clone(), room).await.map_err(part_error)?);
        }
    }
    let shas: Vec<(String, u64)> = staged.iter().map(|st| (st.sha256.clone(), st.size)).collect();
    let inbox_title = name_or(given.inbox.as_deref(), capture::INBOX);
    let title = note.title.clone();
    let parts: Vec<(String, String, String)> = note.parts.iter().map(|p| (p.id.clone(), p.name.clone(), p.mime.clone())).collect();
    let who = by.clone();
    let target2 = target.clone();
    let write = move |c: &rusqlite::Connection| -> ndb::R<_> {
        let now = crate::notebook::now();
        let mut made_inbox = None;
        let n = match &target2 {
            Some(id) => ndb::append(c, id, &text, &who, None, now)?,
            None => {
                let (inbox, made) = capture::inbox(c, &inbox_title, &who, now)?;
                if made {
                    made_inbox = Some(inbox.clone());
                }
                ndb::create(c, &ndb::NewNote { parent: Some(inbox), title, body: text, by: who.clone(), ..Default::default() }, now)?
            }
        };
        for ((id, name, mime), (sha, size)) in parts.iter().zip(&shas) {
            ndb::add_attachment(c, ndb::NewAttachment { note: &n.id, id: Some(id), name, mime, sha256: sha, size: *size, by: &who }, quota, now)?;
        }
        Ok((detail(c, n)?, made_inbox))
    };
    let written = match ingest.as_mut() {
        // A failed write takes the placed blobs no row uses with it.
        Some(ing) => ing.commit_many(staged, write).await.map_err(part_error),
        None => run(services, session, move |c| ndb::tx(c, write)).await,
    };
    let (d, made_inbox) = written?;
    let mut ids = vec![d.id.clone()];
    ids.extend(made_inbox);
    publish(services, session, ids).await;
    Ok((d, target.is_none()))
}

/// `POST /api/notebook/from-mail`: 201 with the new note, or 200 with the
/// note the mail was added to.
pub async fn from_mail(Extension(session): Extension<SessionState>, services: AppServices, headers: HeaderMap, Json(body): Json<NoteFromMailBody>) -> Result<Response, AppError> {
    let (d, made) = note_from_mail(&services, &session, body, by(&headers)).await?;
    Ok((if made { StatusCode::CREATED } else { StatusCode::OK }, Json(d)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct MailLinkBody {
    /// The `mid:` link (or a bare Message-ID); in the body to keep it out of logs.
    pub link: String,
}

/// `POST /api/notebook/mail-link`: `{folder, folder_id, uid}` of the mail
/// a note's `mid:` link names, wherever it is now; 404 `NOTEBOOK_MAIL_GONE`.
pub async fn mail_link(Extension(session): Extension<SessionState>, services: AppServices, Json(body): Json<MailLinkBody>) -> Result<Response, AppError> {
    let gone = || AppError::NotFound("The email is no longer there".into()).with_code(MAIL_GONE);
    let message_id = capture::message_id_of_link(&body.link).ok_or_else(gone)?;
    let reader = session.clone();
    let found = crate::db::pool::with_user_db(&services.db_pool_manager, &session.user_hash, move |c| {
        crate::db::messages::find_by_message_id_in(c, &message_id, |f| crate::routes::messages::may_read(&reader, f).is_ok())
    })
        .await
        .map_err(AppError::InternalError)?;
    let (folder, uid) = found.ok_or_else(gone)?;
    let folder_id = FolderCipher::new(&session.folder_key).encrypt(&folder);
    Ok(Json(serde_json::json!({ "folder": folder, "folder_id": folder_id, "uid": uid })).into_response())
}

/// This module's routes (`routes::registry`): signed in, with CSRF, and 404 NOTEBOOK_DISABLED unless Notes are on (`notebook::guard`).
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::post;

    Routes::new()
        .route("/notebook/inbox", post(inbox))
        .demo_capped(Method::POST, Demo::Write, "notes", 400)
        .route("/notebook/from-mail", post(from_mail))
        .demo_capped(Method::POST, Demo::Write, "notes", 400)
        .route("/notebook/mail-link", post(mail_link))
        .demo(Method::POST, Demo::Write)
        .layer(axum::middleware::from_fn(crate::routes::notebook::guard))
        .authed()
}
