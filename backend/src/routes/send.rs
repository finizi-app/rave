use std::sync::Arc;

use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use crate::auth::session::{ServerEndpoint, SessionState};
use crate::config::AppConfig;
use crate::db;
use crate::error::AppError;
use crate::imap::client::{ImapClient, ImapCredentials};
use crate::mail_transport::MailTransport;
use crate::smtp::client::{AttachmentData, SendableMessage, SmtpClient};
use crate::smtp::types::{PgpInlineFile, PgpMode, PgpSendParams};

use super::draft_paths;

/// IMAP/SMTP credentials for a single send, resolved once at enqueue time
/// (from the live session) and passed down to `perform_send`. The outbox
/// worker builds this same shape from the credentials it holds in memory
/// for the user's worker task.
#[derive(Clone)]
pub(crate) struct SendCredentials {
    pub user_hash: String,
    pub email: String,
    pub password: String,
    /// The IMAP server this login signed in to (the Sent copy goes there).
    pub imap: ServerEndpoint,
    /// The SMTP server it signed in with, when known (a session; a login
    /// kept for background work has none). Used when `imap` is not the
    /// configured server; see [`MailTransport::smtp_login`].
    pub smtp: Option<ServerEndpoint>,
}

impl SendCredentials {
    /// The session's login, on the servers it signed in with.
    pub fn for_session(session: &SessionState) -> Self {
        SendCredentials {
            user_hash: session.user_hash.clone(),
            email: session.email.clone(),
            password: session.password.clone(),
            imap: session.imap_endpoint(),
            smtp: Some(session.smtp_endpoint()),
        }
    }

    /// A kept IMAP login (background work): its SMTP server is not known.
    pub fn for_login(user_hash: &str, creds: &ImapCredentials) -> Self {
        SendCredentials {
            user_hash: user_hash.to_string(),
            email: creds.email.clone(),
            password: creds.password.clone(),
            imap: ServerEndpoint::of_imap(creds),
            smtp: None,
        }
    }

    fn imap_login(&self) -> ImapCredentials {
        self.imap.imap_login(&self.email, &self.password)
    }
}

/// Fully-resolved send job, shared by the immediate-send handler and the
/// outbox worker's deferred send.
pub(crate) struct SendJob {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text_body: String,
    pub html_body: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub draft_id: Option<String>,
    pub from_identity_id: Option<i64>,
    pub pgp: Option<PgpSendParams>,
    /// iCalendar part (see `SendableMessage::calendar`).
    pub calendar: Option<String>,
}

/// Convert a client-supplied `PgpSendRequest` into the internal `PgpSendParams`,
/// validating the micalg against the allow-list. Shared by the immediate-send
/// handler and the outbox enqueue route, both of which take this shape from
/// the client and need the same validation before it's trusted.
/// Takes the request by value: a signed part (attachments and all, up to
/// `PGP_REQUEST_LIMIT`) is moved on, not copied.
pub(crate) fn resolve_pgp_params(pgp_req: PgpSendRequest) -> Result<PgpSendParams, AppError> {
    let mode = match pgp_req.mode.as_str() {
        "sign" => PgpMode::Sign,
        "encrypt" => PgpMode::Encrypt,
        other => return Err(AppError::BadRequest(format!("Unknown PGP mode: {other}"))),
    };
    const ALLOWED_MICALG: &[&str] = &[
        "pgp-sha256", "pgp-sha384", "pgp-sha512", "pgp-sha224",
        "pgp-sha1", "pgp-ripemd160", "pgp-sha3-256", "pgp-sha3-512",
    ];
    let micalg = pgp_req.micalg.unwrap_or_else(|| "pgp-sha256".to_string());
    if !ALLOWED_MICALG.contains(&micalg.as_str()) {
        return Err(AppError::BadRequest(format!("Invalid micalg: {micalg}")));
    }
    let signed_part = match (&mode, pgp_req.signed_part) {
        (PgpMode::Sign, Some(part)) => {
            check_signed_part(&part).map_err(|e| AppError::BadRequest(format!("Invalid signed part: {e}")))?;
            Some(part)
        }
        _ => None,
    };
    let params = PgpSendParams {
        mode,
        signature: pgp_req.signature,
        ciphertext: pgp_req.ciphertext,
        micalg,
        signed_part,
        inline: pgp_req.inline,
        files: pgp_req.files,
    };
    if params.inline {
        // Checked now, so a bad one is a 400 and not a failed send later.
        inline_pgp_parts(&params).map_err(AppError::BadRequest)?;
    } else if !params.files.is_empty() {
        return Err(AppError::BadRequest("Files are only sent with inline PGP".to_string()));
    }
    Ok(params)
}

/// A message with inline PGP as it is sent: a plain message whose text and
/// files are the client's (`inline_pgp_parts`), no PGP/MIME around it. Any
/// other message is returned as it is.
pub(crate) fn inline_pgp_message(message: SendableMessage) -> Result<SendableMessage, String> {
    let Some(pgp) = message.pgp.as_ref().filter(|p| p.inline) else {
        return Ok(message);
    };
    let (text_body, attachments) = inline_pgp_parts(pgp)?;
    Ok(SendableMessage { text_body, html_body: None, attachments, pgp: None, ..message })
}

const BEGIN_PGP_MESSAGE: &str = "-----BEGIN PGP MESSAGE-----";
const BEGIN_PGP_SIGNED: &str = "-----BEGIN PGP SIGNED MESSAGE-----";

/// An inline-PGP message's text and attachments, from what the client made:
/// the text is the armored message (encrypt) or the cleartext-signed text
/// (sign), sent as plain text; the files are its attachments, as they are
/// (each encrypted as `name.pgp`, or a file and its detached `name.sig`).
/// Nothing of the draft goes along (no HTML, no inline images, not the
/// draft's own attachments): the client put in what is to be sent.
pub(crate) fn inline_pgp_parts(pgp: &PgpSendParams) -> Result<(String, Vec<AttachmentData>), String> {
    use base64::Engine;
    let (text, begin) = match pgp.mode {
        PgpMode::Encrypt => (pgp.ciphertext.as_deref(), BEGIN_PGP_MESSAGE),
        PgpMode::Sign => (pgp.signature.as_deref(), BEGIN_PGP_SIGNED),
    };
    let text = text.ok_or("inline PGP needs the armored text")?;
    if !text.trim_start().starts_with(begin) {
        return Err(format!("inline PGP text must start with {begin}"));
    }
    if matches!(pgp.mode, PgpMode::Encrypt) && !text.is_ascii() {
        return Err("an armored message is ASCII".to_string());
    }
    let mut attachments = Vec::with_capacity(pgp.files.len());
    for file in &pgp.files {
        let name = file.filename.trim();
        if name.is_empty() || name.chars().any(|c| c.is_control()) {
            return Err("an inline PGP file needs a name".to_string());
        }
        if file.content_type.parse::<lettre::message::header::ContentType>().is_err() {
            return Err(format!("bad content type for {name}"));
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(file.data.as_bytes())
            .map_err(|_| format!("{name} is not base64"))?;
        attachments.push(AttachmentData {
            filename: name.to_string(),
            content_type: file.content_type.clone(),
            data,
            content_id: None,
        });
    }
    Ok((text.to_string(), attachments))
}

/// A send request with a signed or encrypted body: the message's
/// attachments are in it, base64 (25 MB files, a few of them).
pub(crate) const PGP_REQUEST_LIMIT: usize = 128 * 1024 * 1024;

/// The signed first part goes into the message byte for byte, so it must be a
/// MIME entity that fits there as it is: headers (a Content-Type first), a
/// blank line and a body, 7-bit ASCII with CRLF line ends and no line over 998
/// octets. Its own header block has `Content-*` fields only, as the server
/// builds it (`pgp-body`): no Subject, From or protected headers inside the
/// signature. Its own parts may have boundaries; the signed message's
/// boundary is chosen not to occur in it. Checked in place (it can be large).
fn check_signed_part(part: &str) -> Result<(), &'static str> {
    if part.len() > PGP_REQUEST_LIMIT {
        return Err("too large");
    }
    if !part.is_ascii() || part.contains('\0') {
        return Err("not 7-bit ASCII");
    }
    let content_type = part.get(..13).is_some_and(|p| p.eq_ignore_ascii_case("content-type:"));
    let Some(header_end) = part.find("\r\n\r\n").filter(|_| content_type) else {
        return Err("not a MIME part with headers");
    };
    let headers = &part[..header_end];
    for line in headers.split("\r\n") {
        if line.starts_with([' ', '\t']) {
            continue; // a header folded onto this line
        }
        if !line.get(..8).is_some_and(|n| n.eq_ignore_ascii_case("content-")) || !line.contains(':') {
            return Err("a header other than Content-*");
        }
    }
    if headers.to_ascii_lowercase().contains("protected-headers") {
        return Err("a header other than Content-*");
    }
    for line in part.split("\r\n") {
        if line.contains(['\r', '\n']) {
            return Err("line ends other than CRLF");
        }
        if line.len() > 998 {
            return Err("a line over 998 characters");
        }
    }
    Ok(())
}

/// Build the message, send it over SMTP, best-effort append a copy to the
/// Sent folder, and (if the job came from a draft) clean up the draft's
/// IMAP copy, staging row, and attachment files. Used both by the
/// immediate-send handler and the outbox worker's deferred send — the two
/// only differ in where the credentials and job data come from.
pub(crate) async fn perform_send(
    config: &AppConfig,
    transport: &MailTransport,
    smtp_client: &Arc<dyn SmtpClient>,
    imap_client: &Arc<dyn ImapClient>,
    db_pool_manager: &db::pool::DbPoolManager,
    creds: &SendCredentials,
    job: SendJob,
) -> Result<String, AppError> {
    send_and_keep(config, transport, smtp_client, imap_client, db_pool_manager, creds, job).await.map(|s| s.message_id)
}

/// An AI agent (MCP) never sends as a shared mailbox's address: refused
/// (403 `SHARED_MAILBOX_READ_ONLY`) before anything is sent or queued.
pub(crate) async fn refuse_shared_for_agent(session: &SessionState, db_pool_manager: &db::pool::DbPoolManager, identity_id: Option<i64>) -> Result<(), AppError> {
    let Some(id) = identity_id.filter(|_| session.is_agent()) else { return Ok(()) };
    let identity = db::pool::with_user_db(db_pool_manager, &session.user_hash, move |conn| db::identities::get_identity(conn, id))
        .await
        .map_err(AppError::InternalError)?;
    if identity.is_some_and(|i| i.shared_mailbox_id.is_some()) {
        return Err(crate::shared_mailbox::forbidden(
            crate::error::codes::SHARED_MAILBOX_READ_ONLY,
            "AI agents cannot send as a shared mailbox",
        ));
    }
    Ok(())
}

/// A message sent: its Message-ID, and where its copy in the Sent folder
/// went when the server said (APPENDUID).
pub(crate) struct Sent {
    pub message_id: String,
    pub copy: Option<db::follow_up::SentCopy>,
}

/// [`perform_send`], also telling where the Sent copy went.
pub(crate) async fn send_and_keep(
    config: &AppConfig,
    transport: &MailTransport,
    smtp_client: &Arc<dyn SmtpClient>,
    imap_client: &Arc<dyn ImapClient>,
    db_pool_manager: &db::pool::DbPoolManager,
    creds: &SendCredentials,
    job: SendJob,
) -> Result<Sent, AppError> {
    let identity = match job.from_identity_id {
        Some(identity_id) => Some(
            db::pool::with_user_db(db_pool_manager, &creds.user_hash, move |conn| db::identities::get_identity(conn, identity_id))
                .await
                .map_err(AppError::InternalError)?
                .ok_or_else(|| AppError::NotFound("Identity not found".to_string()))?,
        ),
        None => None,
    };
    // A shared mailbox's address: only for a member who may send now,
    // through the mailbox's own account (never the member's login).
    let shared = identity.as_ref().and_then(|i| i.shared_mailbox_id.map(|id| (id, i.email.clone())));
    let smtp_creds = if let Some((mailbox_id, email)) = &shared {
        crate::shared_mailbox::send_credentials_now(db_pool_manager, config, *mailbox_id, &creds.email, email).await?
    } else {
        // The transport of the From identity (Settings → Identities → Send
        // through), else the configured server with the user's own login.
        let identity_creds = crate::smtp::identity::credentials(
            db_pool_manager,
            &creds.user_hash,
            job.from_identity_id,
            &creds.email,
            config,
            crate::fetch::global().map(|f| f.as_ref()),
        )
        .await?;
        match identity_creds {
            Some(c) => c,
            // Never the configured server for a login to another one.
            None => transport
                .smtp_login(config, &creds.imap, creds.smtp.as_ref(), &creds.email, &creds.password)
                .await?
                .ok_or_else(|| AppError::ServiceUnavailable("SMTP server not configured".to_string()))?,
        }
    };

    // Resolve the From address: use identity if specified, else session email.
    let mut reply_to = None;
    let from_address = if let Some(identity) = identity {
        reply_to = Some(identity.reply_to.trim().to_string()).filter(|r| !r.is_empty());
        if identity.display_name.is_empty() {
            identity.email
        } else {
            format!("\"{}\" <{}>", identity.display_name, identity.email)
        }
    } else {
        creds.email.clone()
    };

    // OpenPGP: the client's signed or encrypted body already holds the HTML,
    // inline images and attachments, so they are not read into memory again
    // (inline PGP: its text and files are in the request too).
    let (html_body, attachments) = if job.pgp.is_some() {
        (None, vec![])
    } else {
        load_body_parts(db_pool_manager, &creds.user_hash, job.draft_id.as_deref(), job.html_body).await?
    };

    let message = SendableMessage {
        from: from_address,
        to: job.to,
        cc: job.cc,
        bcc: job.bcc,
        subject: job.subject,
        text_body: job.text_body,
        html_body,
        in_reply_to: job.in_reply_to,
        reply_to,
        references: job.references,
        attachments,
        auto_submitted: false,
        filter_forward: false,
        pgp: job.pgp,
        calendar: job.calendar,
    };
    let message = inline_pgp_message(message).map_err(AppError::BadRequest)?;

    // Send via SMTP.
    let message_id = smtp_client
        .send_message(&smtp_creds, &message)
        .await
        .map_err(send_error)?;
    db_pool_manager.stats().sent_message(&creds.user_hash, &message);
    if let Some((mailbox_id, _)) = &shared {
        crate::shared_mailbox::record_send_now(db_pool_manager, *mailbox_id, &creds.email, &message.subject).await;
    }

    // Best-effort: append a copy to the Sent folder via IMAP.
    // Don't fail the send if this fails. Invitations, updates and
    // cancellations Rave sends for the user's calendar get none (calendar
    // programs keep none either; the event shows what was sent).
    let mut copy = None;
    if !crate::calendar::scheduling::is_organizer_message(message.calendar.as_deref()) {
        let imap_creds = creds.imap_login();

        match build_rfc822_bytes(&message, &message_id) {
            Err(e) => {
                tracing::warn!(error = %e, "Failed to build RFC822 bytes for Sent copy");
            }
            Ok(rfc822_bytes) => {
                // Look up the actual Sent folder name from the cached folder list.
                // Hardcoding "Sent" fails when the server uses a different name.
                // A shared mailbox's send: its own Sent.
                let shared_sent = shared
                    .as_ref()
                    .and_then(|(id, _)| crate::shared_mailbox::names::root_by_id(*id))
                    .map(|root| root.special(crate::shared_mailbox::Kind::Sent));
                let sent_folder = match shared_sent {
                    Some(folder) => folder,
                    None => db::pool::with_user_db(db_pool_manager, &creds.user_hash, |conn| {
                        Ok(db::folders::find_folder_by_attribute(conn, "\\Sent").ok().flatten())
                    })
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "Sent".to_string()),
                };

                match imap_client
                    .append_located(&imap_creds, &sent_folder, &rfc822_bytes, &["\\Seen"])
                    .await
                {
                    Err(e) => {
                        tracing::warn!(error = %e, folder = %sent_folder, "Failed to append sent message to IMAP Sent folder");
                    }
                    Ok(at) => {
                        copy = at.map(|(uid_validity, uid)| db::follow_up::SentCopy { folder: sent_folder.clone(), uid, uid_validity });
                        // Invalidate the Sent folder cache so the next list_messages
                        // is forced to re-check IMAP rather than returning stale 0.
                        let _ = db::pool::with_user_db(db_pool_manager, &creds.user_hash, {
                            let sent_folder = sent_folder.clone();
                            move |conn| db::folders::invalidate_folder_freshness(conn, &sent_folder)
                        })
                        .await;
                        // Have the sync cache the copy now (and announce
                        // Sent), so Sent lists it as soon as the send is done.
                        crate::realtime::worker::ring_after_append(&creds.user_hash);
                    }
                }
            }
        }
    }

    // Clean up draft and attachment files after successful send.
    if let Some(ref draft_id) = job.draft_id {
        cleanup_draft(config, db_pool_manager, creds, draft_id, imap_client).await;
    }

    Ok(Sent { message_id, copy })
}

/// A failed SMTP submission, with a code for the client to translate.
pub(crate) fn send_error(e: crate::smtp::error::SmtpError) -> AppError {
    use crate::error::codes;
    use crate::smtp::error::SmtpError;
    let err = AppError::ServiceUnavailable(format!("Failed to send email: {e}"));
    match e {
        SmtpError::ConnectionFailed(c) => err.with_code(c.code()),
        SmtpError::AuthenticationFailed => err.with_code(codes::SMTP_AUTH_FAILED),
        SmtpError::Rejected(reply) => err.with_code(codes::SEND_REJECTED).with_detail(reply),
        SmtpError::SendFailed(reason) => err.with_code(codes::SEND_FAILED).with_detail(reason),
        SmtpError::InvalidAddress(addr) => {
            AppError::BadRequest(format!("Not a valid address: {addr}")).with_code(codes::INVALID_RECIPIENT).with_detail(addr)
        }
    }
}

/// Whether a failed `perform_send` is worth retrying. Setup-time failures
/// (bad config, missing identity, unreadable attachment) won't fix
/// themselves on a blind retry; SMTP auth failures mean the stored
/// password is wrong and retrying just repeats the same rejection. Likewise
/// for permanent (5xx) rejections, e.g. a policy or recipient refusal.
/// Connection/transient send failures are the only ones worth another attempt.
pub(crate) fn is_retryable(err: &AppError) -> bool {
    match err {
        AppError::ServiceUnavailable(msg) => {
            !msg.contains("Authentication failed") && !msg.contains("Rejected by server")
        }
        AppError::Coded { inner, .. } => is_retryable(inner),
        AppError::InternalError(_) | AppError::NotFound(_) | AppError::BadRequest(_) | AppError::Unauthorized(_) | AppError::Status { .. } => false,
    }
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct PgpSendRequest {
    pub mode: String,
    pub signature: Option<String>,
    pub ciphertext: Option<String>,
    pub micalg: Option<String>,
    /// Sign: the first MIME part exactly as signed (RFC 3156), sent as it is.
    #[serde(default)]
    pub signed_part: Option<String>,
    /// Inline PGP instead of PGP/MIME: the message is sent as plain text,
    /// `ciphertext` (encrypt) or `signature` (sign: the whole
    /// cleartext-signed text) as its text, `files` as its attachments.
    #[serde(default)]
    pub inline: bool,
    /// Inline PGP: the attachments as they go (`name.pgp`, or files and
    /// their `name.sig`), in place of the draft's.
    #[serde(default)]
    pub files: Vec<PgpInlineFile>,
}

/// Shared request body for both `POST /api/messages/send` (immediate) and
/// `POST /api/outbox` (queued). Both send flows take the exact same shape.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct SendRequest {
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    #[serde(default)]
    pub subject: String,
    pub text_body: Option<String>,
    pub html_body: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// If sending from a draft, include the draft ID to load attachments
    /// and clean up after send.
    pub draft_id: Option<String>,
    /// Optional identity ID to use as the From address.
    /// If not provided, falls back to the session email.
    pub from_identity_id: Option<i64>,
    /// PGP/MIME parameters computed by the client-side worker.
    pub pgp: Option<PgpSendRequest>,
    /// "Send later": when to send, as an RFC 3339 instant (the browser
    /// turns the user's local pick into UTC). Only the outbox honours it;
    /// absent or null means the usual undo-send delay.
    #[serde(default)]
    pub send_at: Option<String>,
    /// "Remind me if no reply in N days" (1 to `follow_up::MAX_DAYS`): the
    /// message comes back to the inbox when nobody has replied by then.
    #[serde(default)]
    pub follow_up_days: Option<i64>,
}

/// The follow-up reminder's days, checked.
pub(crate) fn follow_up_days(days: Option<i64>) -> Result<Option<i64>, AppError> {
    match days {
        None => Ok(None),
        Some(d) if (1..=crate::follow_up::MAX_DAYS).contains(&d) => Ok(Some(d)),
        Some(_) => Err(AppError::BadRequest(format!("follow_up_days must be 1 to {}", crate::follow_up::MAX_DAYS))),
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct SendResponse {
    pub status: String,
    pub message_id: String,
}

/// Handler for `POST /api/messages/send`.
///
/// Sends immediately, bypassing the outbox/undo-delay queue. Kept as a
/// direct API primitive; the webmail frontend itself goes through
/// `POST /api/outbox` so sends are undoable and retryable.
pub async fn send_message_handler(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(transport): Extension<Arc<MailTransport>>,
    Extension(smtp_client): Extension<Arc<dyn SmtpClient>>,
    Extension(imap_client): Extension<Arc<dyn ImapClient>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(mut req): Json<SendRequest>,
) -> Result<Response, AppError> {
    clean_recipients(&mut req);
    validate_send_request(&req)?;
    refuse_shared_for_agent(&session, &db_pool_manager, req.from_identity_id).await?;
    let draft_id = normalize_optional_draft_id(req.draft_id.as_deref())?;

    let pgp = req.pgp.take().map(resolve_pgp_params).transpose()?;
    let follow_up_days = follow_up_days(req.follow_up_days)?;

    // A draft also queued in the Outbox ("Send later") goes only once.
    if let Some(d) = draft_id.clone() {
        let outcome = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
            db::outbox::cancel_for_draft(conn, &d)
        })
        .await
        .map_err(AppError::InternalError)?;
        match outcome {
            db::outbox::DraftResend::Sending => {
                return Err(AppError::BadRequest(crate::routes::outbox::DRAFT_IN_FLIGHT.to_string()));
            }
            // The web client sends through the Outbox and is told there; a
            // direct-API caller sees the queue change on its next list.
            db::outbox::DraftResend::Cancelled(_) => {}
        }
    }

    let creds = SendCredentials::for_session(&session);
    let follow_up = follow_up_days.map(|days| (days, req.subject.clone(), req.in_reply_to.clone(), req.references.clone()));
    let job = SendJob {
        to: req.to,
        cc: req.cc,
        bcc: req.bcc,
        subject: req.subject,
        text_body: req.text_body.unwrap_or_default(),
        html_body: req.html_body,
        in_reply_to: req.in_reply_to,
        references: req.references,
        draft_id,
        from_identity_id: req.from_identity_id,
        pgp,
        calendar: None,
    };

    let Sent { message_id, copy } = send_and_keep(&config, &transport, &smtp_client, &imap_client, &db_pool_manager, &creds, job).await?;

    if let Some((days, subject, in_reply_to, references)) = follow_up {
        let mid = message_id.clone();
        let saved = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
            let now = chrono::Utc::now().timestamp();
            let thread = db::messages::compute_thread_id(Some(&mid), in_reply_to.as_deref(), references.as_deref());
            db::follow_up::add_sent(conn, &db::follow_up::SentFollowUp { message_id: &mid, thread_id: thread.as_deref(), subject: &subject, days, sent_at: now, remind_at: now + days * db::follow_up::DAY, copy: copy.as_ref() }, now).map(|_| ())
        })
        .await;
        match saved {
            Ok(()) => db_pool_manager.stats().bump(&session.user_hash, crate::internal_stats::Key::FollowUps),
            Err(e) => tracing::warn!(error = %e, "Follow-up: could not save the reminder"),
        }
    }

    Ok(Json(SendResponse {
        status: "sent".to_string(),
        message_id,
    })
    .into_response())
}

/// A recipient pasted from a link ("mailto:anna@example.com?subject=Hi", or
/// "Anna <mailto:anna@example.com>") becomes the plain address.
pub(crate) fn clean_recipient(raw: &str) -> String {
    fn strip(s: &str) -> &str {
        let s = s.trim();
        let s = match s.get(..7) {
            Some(p) if p.eq_ignore_ascii_case("mailto:") => &s[7..],
            _ => return s,
        };
        s.split('?').next().unwrap_or("").trim()
    }
    let raw = raw.trim();
    match (raw.find('<'), raw.ends_with('>')) {
        (Some(open), true) => format!("{}<{}>", &raw[..open], strip(&raw[open + 1..raw.len() - 1])),
        _ => strip(raw).to_string(),
    }
}

/// [`clean_recipient`] on every recipient of a send request.
pub(crate) fn clean_recipients(req: &mut SendRequest) {
    for list in [&mut req.to, &mut req.cc, &mut req.bcc] {
        for a in list.iter_mut() {
            *a = clean_recipient(a);
        }
        list.retain(|a| !a.is_empty());
    }
}

/// Validate recipients and subject/body presence. Shared by the immediate-send
/// handler and the outbox enqueue route, since both take the same request shape.
pub(crate) fn validate_send_request(req: &SendRequest) -> Result<(), AppError> {
    if let Some(bad) = req.to.iter().chain(&req.cc).chain(&req.bcc).find(|a| a.parse::<lettre::message::Mailbox>().is_err()) {
        return Err(AppError::BadRequest(format!("Not a valid address: {bad}"))
            .with_code(crate::error::codes::INVALID_RECIPIENT)
            .with_detail(bad.clone()));
    }
    if req.to.is_empty() && req.cc.is_empty() && req.bcc.is_empty() {
        return Err(AppError::BadRequest(
            "At least one recipient is required".to_string(),
        )
        .with_code(crate::error::codes::NO_RECIPIENTS));
    }

    let has_subject = !req.subject.trim().is_empty();
    let has_text = req.text_body.as_deref().is_some_and(|t| !t.trim().is_empty());
    let has_html = req.html_body.as_deref().is_some_and(|h| !h.trim().is_empty());
    if !has_subject && !has_text && !has_html {
        return Err(AppError::BadRequest(
            "Subject or body is required".to_string(),
        )
        .with_code(crate::error::codes::EMPTY_MESSAGE));
    }

    Ok(())
}

/// Validate and canonicalise an optional draft id from a send/outbox request.
/// Rejects non-UUID values before they can reach filesystem cleanup code.
pub(crate) fn normalize_optional_draft_id(
    draft_id: Option<&str>,
) -> Result<Option<String>, AppError> {
    draft_id
        .map(draft_paths::parse_draft_id)
        .transpose()
        .map(|id| id.map(|uuid| uuid.to_string()))
}

/// The HTML and the attachments a message goes with: the draft's files, and
/// the original's inline images a quoted reply or a forward shows from
/// /api/inline/..., which go as cid: parts of this message instead.
async fn load_body_parts(
    db_pool_manager: &db::pool::DbPoolManager,
    user_hash: &str,
    draft_id: Option<&str>,
    html_body: Option<String>,
) -> Result<(Option<String>, Vec<AttachmentData>), AppError> {
    let mut attachments = match draft_id {
        Some(draft_id) => load_draft_attachments(db_pool_manager, user_hash, draft_id).await?,
        None => vec![],
    };
    let html_body = match html_body {
        Some(html) if html.contains("/api/inline/") => {
            let (html, parts) = db::pool::with_user_db(db_pool_manager, user_hash, move |conn| {
                Ok(crate::inline_parts::resolve_for_send(&html, |key, part| {
                    db::inline_parts::get(conn, key, part).ok().flatten()
                }))
            })
            .await
            .map_err(AppError::InternalError)?;
            attachments.extend(parts.into_iter().map(|p| AttachmentData {
                filename: crate::inline_parts::display_name(p.filename.as_deref(), &p.content_type, p.part),
                content_type: p.content_type,
                data: p.data,
                content_id: Some(p.content_id),
            }));
            Some(html)
        }
        other => other,
    };
    Ok((html_body, attachments))
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct PgpBodyResponse {
    /// The message's MIME body (text, HTML, inline images, attachments) in
    /// 7-bit form with CRLF line ends: what the client signs and sends back
    /// as `pgp.signed_part`, or encrypts as the message's content.
    pub part: String,
}

/// Handler for `POST /api/messages/pgp-body`: the body the message of this
/// send request would have, for the client to sign or encrypt (OpenPGP/MIME,
/// RFC 3156: the signature covers these bytes as they are sent).
pub async fn pgp_body_handler(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(mut req): Json<SendRequest>,
) -> Result<Response, AppError> {
    clean_recipients(&mut req);
    validate_send_request(&req)?;
    let draft_id = normalize_optional_draft_id(req.draft_id.as_deref())?;
    let (html_body, attachments) =
        load_body_parts(&db_pool_manager, &session.user_hash, draft_id.as_deref(), req.html_body).await?;
    let message = SendableMessage {
        from: session.email.clone(),
        to: vec![],
        cc: vec![],
        bcc: vec![],
        subject: String::new(),
        text_body: req.text_body.unwrap_or_default(),
        html_body,
        in_reply_to: None,
        reply_to: None,
        references: None,
        attachments,
        auto_submitted: false,
        filter_forward: false,
        pgp: None,
        calendar: None,
    };
    let part = String::from_utf8(body_part(&message, true).formatted())
        .map_err(|_| AppError::InternalError("the message body is not 7-bit".to_string()))?;
    Ok(Json(PgpBodyResponse { part }).into_response())
}

/// Load attachment data from disk for a given draft.
async fn load_draft_attachments(
    db_pool_manager: &db::pool::DbPoolManager,
    user_hash: &str,
    draft_id: &str,
) -> Result<Vec<AttachmentData>, AppError> {
    let draft_id = draft_paths::parse_draft_id(draft_id)?.to_string();
    let db_attachments = db::pool::with_user_db(db_pool_manager, user_hash, {
        let draft_id = draft_id.to_string();
        move |conn| db::drafts::get_draft_attachments(conn, &draft_id)
    })
    .await
    .map_err(AppError::InternalError)?;

    let mut attachments = Vec::new();
    for att in db_attachments {
        let data = std::fs::read(&att.file_path).map_err(|e| {
            AppError::InternalError(format!(
                "Failed to read attachment file '{}': {e}",
                att.filename
            ))
        })?;
        attachments.push(AttachmentData {
            filename: att.filename,
            content_type: att.content_type,
            data,
            content_id: Some(att.id),
        });
    }
    Ok(attachments)
}

struct DraftCleanupPreState {
    imap_uid: Option<u32>,
    drafts_folder: String,
}

/// Clean up draft record and attachment files from disk after successful send.
async fn cleanup_draft(
    config: &AppConfig,
    db_pool_manager: &db::pool::DbPoolManager,
    creds: &SendCredentials,
    draft_id: &str,
    imap_client: &Arc<dyn ImapClient>,
) {
    // Outbox rows may predate this validation, so guard here too: a malformed
    // draft id must never reach the filesystem cleanup below.
    let draft_uuid = match draft_paths::parse_draft_id(draft_id) {
        Ok(uuid) => uuid,
        Err(_) => {
            tracing::warn!(draft_id, "Skipping draft cleanup: invalid draft id");
            return;
        }
    };
    let draft_id = draft_uuid.to_string();
    let user_hash = creds.user_hash.as_str();
    let pre = db::pool::with_user_db(db_pool_manager, user_hash, {
        let draft_id = draft_id.clone();
        move |conn| {
            let imap_uid = db::drafts::get_staging(conn, &draft_id)
                .ok()
                .flatten()
                .and_then(|s| s.imap_uid);
            let drafts_folder = db::folders::find_folder_by_attribute(conn, "\\Drafts")
                .ok()
                .flatten()
                .unwrap_or_else(|| "Drafts".to_string());
            Ok(DraftCleanupPreState { imap_uid, drafts_folder })
        }
    })
    .await;

    let Ok(DraftCleanupPreState { imap_uid, drafts_folder }) = pre else {
        tracing::warn!("Failed to open DB during draft cleanup");
        return;
    };

    // Expunge the IMAP Drafts copy before deleting the staging record.
    if let Some(uid) = imap_uid
        {
            let imap_creds = creds.imap_login();
            if let Err(e) = imap_client.expunge_message(&imap_creds, &drafts_folder, uid).await {
                tracing::warn!(error = %e, uid = uid, "Failed to expunge draft from IMAP after send");
            }
        }

    let staging_result = db::pool::with_user_db(db_pool_manager, user_hash, {
        let draft_id = draft_id.to_string();
        move |conn| db::drafts::delete_staging(conn, &draft_id)
    })
    .await;
    if let Err(e) = staging_result {
        tracing::warn!(error = %e, "Failed to delete draft staging after send");
    }

    let att_dir = match draft_paths::attachment_dir(&config.data_dir, user_hash, draft_uuid) {
        Ok(dir) => dir,
        Err(_) => {
            tracing::warn!(draft_id, "Skipping draft cleanup: invalid attachment path");
            return;
        }
    };
    if att_dir.exists()
        && let Err(e) = tokio::fs::remove_dir_all(&att_dir).await
    {
        tracing::warn!(error = %e, path = %att_dir.display(), "Failed to clean up attachment directory");
    }
}

/// The message's MIME body: text and HTML (with its inline images), the
/// calendar invitation, and the attachments. `seven_bit` (OpenPGP, RFC 3156:
/// the signed or encrypted part must survive any mail server unchanged):
/// text as quoted-printable, files as base64, a forwarded message as it is
/// only when it is 7-bit.
pub(crate) fn body_part(message: &SendableMessage, seven_bit: bool) -> lettre::message::MultiPart {
    use lettre::message::{header::ContentTransferEncoding, header::ContentType, Attachment, Body, MultiPart, SinglePart};
    use crate::smtp::client::attachment_part;

    let text = |ct: ContentType, body: &str| -> SinglePart {
        if seven_bit
            && let Ok(b) = Body::new_with_encoding(body.to_string(), ContentTransferEncoding::QuotedPrintable)
        {
            let b = Body::dangerous_pre_encoded(escape_from_lines(b.into_vec()), ContentTransferEncoding::QuotedPrintable);
            return SinglePart::builder().content_type(ct).body(b);
        }
        SinglePart::builder().content_type(ct).body(body.to_string())
    };
    let file = |data: &[u8]| -> Body {
        if seven_bit
            && let Ok(b) = Body::new_with_encoding(data.to_vec(), ContentTransferEncoding::Base64)
        {
            return b;
        }
        Body::new(data.to_vec())
    };

    let html_body = message.html_body.as_deref().unwrap_or("");
    let (inline_atts, file_atts): (Vec<_>, Vec<_>) = message.attachments.iter().partition(|att| {
        att.content_id
            .as_ref()
            .is_some_and(|cid| html_body.contains(&format!("cid:{cid}")))
    });

    let plain = text(ContentType::TEXT_PLAIN, &message.text_body);
    let body = match message.html_body {
        Some(ref html) if inline_atts.is_empty() => {
            MultiPart::alternative().singlepart(plain).singlepart(text(ContentType::TEXT_HTML, html))
        }
        Some(ref html) => {
            let mut related = MultiPart::related().singlepart(text(ContentType::TEXT_HTML, html));
            for att in &inline_atts {
                let ct: ContentType = att.content_type.parse().unwrap_or(ContentType::TEXT_PLAIN);
                let cid = att.content_id.as_deref().unwrap_or("unknown");
                related = related.singlepart(Attachment::new_inline(cid.to_string()).body(file(&att.data), ct));
            }
            MultiPart::alternative().singlepart(plain).multipart(related)
        }
        None => MultiPart::alternative().singlepart(plain),
    };
    let body = match &message.calendar {
        Some(ics) => body.singlepart(crate::smtp::client::calendar_part(ics)),
        None => body,
    };

    if file_atts.is_empty() {
        return body;
    }
    let mut mixed = MultiPart::mixed().multipart(body);
    for att in &file_atts {
        mixed = mixed.singlepart(attachment_part(&att.filename, &att.data, &att.content_type, seven_bit));
    }
    mixed
}

/// A quoted-printable body with no line starting "From ": that is written as
/// `=46rom ` (RFC 3156 §3), as an mbox-style relay would put ">" before it and
/// break the signature. Still at most 76 characters a line (a soft break after
/// it when the line would be longer).
fn escape_from_lines(qp: Vec<u8>) -> Vec<u8> {
    if !qp.starts_with(b"From ") && !qp.windows(6).any(|w| w == b"\nFrom ") {
        return qp;
    }
    let mut out = Vec::with_capacity(qp.len() + 64);
    for (i, line) in qp.split(|&b| b == b'\n').enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        match line.strip_prefix(b"From ") {
            Some(rest) => {
                out.extend_from_slice(b"=46rom ");
                let text_len = rest.strip_suffix(b"\r").unwrap_or(rest).len();
                if text_len + 7 > 76 {
                    out.extend_from_slice(b"=\r\n");
                }
                out.extend_from_slice(rest);
            }
            None => out.extend_from_slice(line),
        }
    }
    out
}

/// Build RFC822 bytes from a SendableMessage for IMAP APPEND.
/// If the message has PGP params set, produces a PGP/MIME-wrapped RFC 822 message.
pub(crate) fn build_rfc822_bytes(message: &SendableMessage, message_id: &str) -> Result<Vec<u8>, String> {
    use lettre::message::Mailbox;

    let from_mailbox: Mailbox = message
        .from
        .parse()
        .map_err(|e: lettre::address::AddressError| e.to_string())?;

    let mut builder = lettre::Message::builder()
        .from(from_mailbox)
        .subject(&message.subject)
        .message_id(Some(message_id.to_string()));

    for addr in &message.to {
        let mailbox: Mailbox = addr.parse().map_err(|e: lettre::address::AddressError| e.to_string())?;
        builder = builder.to(mailbox);
    }
    for addr in &message.cc {
        let mailbox: Mailbox = addr.parse().map_err(|e: lettre::address::AddressError| e.to_string())?;
        builder = builder.cc(mailbox);
    }
    if let Some(mailbox) = message.reply_to.as_deref().and_then(|r| r.parse::<Mailbox>().ok()) {
        builder = builder.reply_to(mailbox);
    }
    if let Some(ref irt) = message.in_reply_to {
        builder = builder.in_reply_to(irt.clone());
    }
    if let Some(ref refs) = message.references {
        builder = builder.references(refs.clone());
    }
    if message.auto_submitted {
        use lettre::message::header::{HeaderName, HeaderValue};
        let name = HeaderName::new_from_ascii_str("Auto-Submitted");
        builder = builder.raw_header(HeaderValue::new(name, "auto-replied".to_string()));
    }
    if message.filter_forward {
        use lettre::message::header::{HeaderName, HeaderValue};
        let name = HeaderName::new_from_ascii_str(crate::smtp::types::FILTER_FORWARD_HEADER);
        builder = builder.raw_header(HeaderValue::new(name, "yes".to_string()));
    }

    // OpenPGP: the headers only, under the signed or encrypted body (the
    // attachments are in that already).
    if let Some(ref pgp) = message.pgp {
        use crate::smtp::client::{pgp_headers_only, wrap_pgp_mime};
        let email = builder.multipart(pgp_headers_only(pgp, &message.text_body)).map_err(|e| e.to_string())?;
        return wrap_pgp_mime(&email.formatted(), pgp);
    }

    let email = builder.multipart(body_part(message, false)).map_err(|e| e.to_string())?;
    Ok(email.formatted())
}


/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::post;

    Routes::new()
        // A signed or encrypted message carries its attachments in the request.
        .route(
            "/messages/send",
            post(send_message_handler).layer(axum::extract::DefaultBodyLimit::max(PGP_REQUEST_LIMIT)),
        )
        .demo(Method::POST, Demo::Send)
        .route("/messages/pgp-body", post(pgp_body_handler))
        .authed()
}

#[cfg(test)]
mod signed_part_tests {
    use super::*;

    fn message_with_everything() -> SendableMessage {
        SendableMessage {
            from: "anna@provider.example".into(),
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: String::new(),
            text_body: format!("Grüße aus Köln – {}", "ein langer Satz ".repeat(20)),
            html_body: Some("<p>Grüße <b>aus</b> Köln</p><img src=\"cid:logo\">".into()),
            in_reply_to: None,
            reply_to: None,
            references: None,
            attachments: vec![
                AttachmentData { filename: "logo.png".into(), content_type: "image/png".into(), data: vec![0x89, b'P', b'N', b'G', 0, 1], content_id: Some("logo".into()) },
                AttachmentData { filename: "Bericht.pdf".into(), content_type: "application/pdf".into(), data: vec![b'%', b'P', b'D', b'F', 0xff, 0], content_id: Some("a1".into()) },
                AttachmentData { filename: "notes.txt".into(), content_type: "text/plain".into(), data: "Größe\n".as_bytes().to_vec(), content_id: Some("a2".into()) },
                AttachmentData { filename: "Weiter.eml".into(), content_type: "message/rfc822".into(), data: "Subject: Hallo\r\n\r\nBis bald\r\n".as_bytes().to_vec(), content_id: Some("a3".into()) },
            ],
            auto_submitted: false,
            filter_forward: false,
            pgp: None,
            calendar: None,
        }
    }

    #[test]
    fn the_body_for_openpgp_is_7bit_with_everything_in_it() {
        let part = String::from_utf8(body_part(&message_with_everything(), true).formatted()).unwrap();
        assert!(part.is_ascii(), "{part}");
        assert!(!part.replace("\r\n", "").contains('\n'), "CRLF only");
        assert!(part.split("\r\n").all(|l| l.len() <= 998));
        assert!(part.starts_with("Content-Type: multipart/mixed;"), "{part}");
        for needle in ["multipart/alternative", "multipart/related", "text/plain", "text/html", "image/png", "application/pdf", "message/rfc822", "filename=\"Bericht.pdf\""] {
            assert!(part.contains(needle), "{needle}: {part}");
        }
        for cte in part.lines().filter(|l| l.starts_with("Content-Transfer-Encoding:")) {
            assert!(cte.ends_with("quoted-printable") || cte.ends_with("base64") || cte.ends_with("7bit"), "{cte}");
        }
        // And the same with check_signed_part, as the send request is checked.
        assert_eq!(check_signed_part(&part), Ok(()));
    }

    #[test]
    fn the_body_as_sent_otherwise_is_unchanged_in_kind() {
        let mut message = message_with_everything();
        message.attachments.push(AttachmentData {
            filename: "Gruss.eml".into(),
            content_type: "message/rfc822".into(),
            data: "Subject: Hallo\r\n\r\nTschüss\r\n".as_bytes().to_vec(),
            content_id: Some("a4".into()),
        });
        let part = String::from_utf8_lossy(&body_part(&message, false).formatted()).into_owned();
        assert!(part.contains("Content-Transfer-Encoding: 8bit"), "8bit as before: {part}");
    }

    #[test]
    fn a_signed_part_with_its_own_parts_is_taken_and_sent_as_it_is() {
        let part = String::from_utf8(body_part(&message_with_everything(), true).formatted()).unwrap();
        let params = sign(Some(&part)).unwrap();
        let out = crate::smtp::client::wrap_pgp_mime(b"From: anna@provider.example\r\nSubject: Hi\r\n\r\nx", &params).unwrap();
        let out = String::from_utf8(out).unwrap();
        let boundary = out.split("boundary=\"").nth(1).unwrap().split('"').next().unwrap();
        let first = out.split(&format!("--{boundary}\r\n")).nth(1).unwrap();
        assert_eq!(first.strip_suffix("\r\n").unwrap(), part);
    }

    fn sign(part: Option<&str>) -> Result<PgpSendParams, AppError> {
        resolve_pgp_params(PgpSendRequest {
            mode: "sign".into(),
            signature: Some("sig".into()),
            ciphertext: None,
            micalg: Some("pgp-sha512".into()),
            signed_part: part.map(str::to_string),
            inline: false,
            files: vec![],
        })
    }

    fn with_recipients(pgp: PgpSendParams) -> SendableMessage {
        SendableMessage {
            to: vec!["bob@own.example".into()],
            subject: "Bericht".into(),
            in_reply_to: Some("<earlier@provider.example>".into()),
            pgp: Some(pgp),
            ..message_with_everything()
        }
    }

    #[test]
    fn with_openpgp_only_the_headers_are_built_under_the_body_from_the_client() {
        let encrypt = resolve_pgp_params(PgpSendRequest {
            mode: "encrypt".into(),
            signature: None,
            ciphertext: Some("-----BEGIN PGP MESSAGE-----\nabc\n-----END PGP MESSAGE-----\n".into()),
            micalg: None,
            signed_part: None,
            inline: false,
            files: vec![],
        })
        .unwrap();
        for pgp in [encrypt, sign(Some(PART)).unwrap()] {
            let out = String::from_utf8(build_rfc822_bytes(&with_recipients(pgp), "<id@provider.example>").unwrap()).unwrap();
            for header in ["From: anna@provider.example", "To: bob@own.example", "Subject: Bericht", "In-Reply-To: <earlier@provider.example>", "Message-ID: <id@provider.example>"] {
                assert!(out.contains(header), "{header}: {out}");
            }
            // The files are in what the client signed or encrypted, not built again.
            for not_built in ["Bericht.pdf", "logo.png", "multipart/alternative", "multipart/mixed"] {
                assert!(!out.contains(not_built), "{not_built}: {out}");
            }
        }
    }

    #[test]
    fn a_signature_of_an_older_client_still_covers_the_text() {
        let message = with_recipients(sign(None).unwrap());
        let out = build_rfc822_bytes(&message, "<id@provider.example>").unwrap();
        let parsed = mail_parser::MessageParser::default().parse(&out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("multipart/signed"));
        // The receiver reads the text decoded, not as quoted-printable.
        assert_eq!(parsed.body_text(0).unwrap().trim_end(), message.text_body.trim_end());
    }

    #[test]
    fn a_signature_of_an_older_client_keeps_the_text_after_a_line_starting_with_dashes() {
        for text in [
            "Hello Bob\n\n-----Original Message-----\nFrom: alice@example.com\n\nHi\n-- \nAlice",
            "Grüße, Bob\n-- \nAlice\n--\nexample.com",
        ] {
            let message = SendableMessage { text_body: text.into(), ..with_recipients(sign(None).unwrap()) };
            let out = build_rfc822_bytes(&message, "<id@example.com>").unwrap();
            let parsed = mail_parser::MessageParser::default().parse(&out).unwrap();
            let got = parsed.body_text(0).unwrap().replace("\r\n", "\n");
            assert_eq!(got.trim_end(), text, "{}", String::from_utf8_lossy(&out));
        }
    }

    const PART: &str = "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nHello=20\r\nworld";

    const ARMORED: &str = "-----BEGIN PGP MESSAGE-----\n\nwV4DAAAAAAAAAAASAQdAabc=\n=AbCd\n-----END PGP MESSAGE-----\n";
    const CLEARTEXT: &str = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\nGrüße aus Köln\n- From here on\n- -- \nAnna\n-----BEGIN PGP SIGNATURE-----\n\nwnUEARYKAB0WIQ=\n=XyZ1\n-----END PGP SIGNATURE-----\n";

    fn b64(data: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    fn inline(mode: &str, text: &str, files: Vec<PgpInlineFile>) -> Result<PgpSendParams, AppError> {
        resolve_pgp_params(PgpSendRequest {
            mode: mode.into(),
            signature: (mode == "sign").then(|| text.to_string()),
            ciphertext: (mode == "encrypt").then(|| text.to_string()),
            micalg: None,
            signed_part: None,
            inline: true,
            files,
        })
    }

    fn file(name: &str, content_type: &str, data: &[u8]) -> PgpInlineFile {
        PgpInlineFile { filename: name.into(), content_type: content_type.into(), data: b64(data) }
    }

    /// The message as it goes: converted, built and read back as a receiver would.
    fn sent(pgp: PgpSendParams) -> (String, Vec<(String, String, Vec<u8>)>) {
        let message = inline_pgp_message(with_recipients(pgp)).unwrap();
        assert!(message.pgp.is_none(), "inline PGP is a plain message");
        let raw = build_rfc822_bytes(&message, "<id@provider.example>").unwrap();
        let out = String::from_utf8_lossy(&raw).to_string();
        for not_there in ["multipart/encrypted", "multipart/signed", "text/html", "logo.png", "notes.txt", "Weiter.eml"] {
            assert!(!out.contains(not_there), "{not_there}: {out}");
        }
        let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let text = parsed.body_text(0).unwrap().replace("\r\n", "\n");
        let files = parsed
            .attachments()
            .map(|a| {
                use mail_parser::MimeHeaders;
                let ct = a.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or(""))).unwrap_or_default();
                (a.attachment_name().unwrap_or("").to_string(), ct, a.contents().to_vec())
            })
            .collect();
        (text, files)
    }

    #[test]
    fn inline_encryption_sends_the_armored_text_as_plain_text_and_each_file_as_pgp() {
        let encrypted = [0x85, 0x01, 0x0c, 0x03, 0xff, 0x00, 0x7f];
        let pgp = inline("encrypt", ARMORED, vec![file("Bericht.pdf.pgp", "application/octet-stream", &encrypted)]).unwrap();
        let (text, files) = sent(pgp);
        assert_eq!(text.trim_end(), ARMORED.trim_end());
        assert_eq!(files, vec![("Bericht.pdf.pgp".to_string(), "application/octet-stream".to_string(), encrypted.to_vec())]);
    }

    #[test]
    fn inline_signing_sends_the_cleartext_unchanged_with_the_files_and_their_signatures() {
        let pdf = b"%PDF-1.4\n\xff\x00".to_vec();
        let sig = b"-----BEGIN PGP SIGNATURE-----\n\nwnUE\n-----END PGP SIGNATURE-----\n".to_vec();
        let pgp = inline(
            "sign",
            CLEARTEXT,
            vec![file("Bericht.pdf", "application/pdf", &pdf), file("Bericht.pdf.sig", "application/pgp-signature", &sig)],
        )
        .unwrap();
        let (text, files) = sent(pgp);
        // Byte for byte (UTF-8, the dash-escaped lines): what the signature covers.
        assert_eq!(text.trim_end(), CLEARTEXT.trim_end());
        assert_eq!(
            files,
            vec![
                ("Bericht.pdf".to_string(), "application/pdf".to_string(), pdf),
                ("Bericht.pdf.sig".to_string(), "application/pgp-signature".to_string(), sig),
            ]
        );
    }

    #[test]
    fn the_text_part_of_inline_pgp_is_text_plain_in_utf8() {
        let message = inline_pgp_message(with_recipients(inline("sign", CLEARTEXT, vec![]).unwrap())).unwrap();
        let out = String::from_utf8(build_rfc822_bytes(&message, "<id@provider.example>").unwrap()).unwrap();
        let ct = out.lines().find(|l| l.to_ascii_lowercase().starts_with("content-type: text/plain")).unwrap_or("");
        assert!(ct.to_ascii_lowercase().contains("charset=utf-8"), "{out}");
    }

    #[test]
    fn inline_pgp_needs_armored_text_and_good_files() {
        assert!(inline("encrypt", "Hello in the clear", vec![]).is_err());
        assert!(inline("sign", ARMORED, vec![]).is_err(), "sign takes a cleartext signature");
        assert!(inline("encrypt", CLEARTEXT, vec![]).is_err());
        assert!(inline("encrypt", ARMORED, vec![PgpInlineFile { filename: "a.pgp".into(), content_type: "application/octet-stream".into(), data: "not base64!".into() }]).is_err());
        assert!(inline("encrypt", ARMORED, vec![file("", "application/octet-stream", b"x")]).is_err());
        assert!(inline("encrypt", ARMORED, vec![file("a\r\nb.pgp", "application/octet-stream", b"x")]).is_err());
        assert!(inline("encrypt", ARMORED, vec![file("a.pgp", "not a type", b"x")]).is_err());
        // Files belong to inline PGP only (PGP/MIME has them in its body).
        let mime = resolve_pgp_params(PgpSendRequest {
            mode: "encrypt".into(),
            signature: None,
            ciphertext: Some(ARMORED.into()),
            micalg: None,
            signed_part: None,
            inline: false,
            files: vec![file("a.pgp", "application/octet-stream", b"x")],
        });
        assert!(mime.is_err());
    }

    #[test]
    fn pgp_mime_is_not_touched_by_the_inline_conversion() {
        let encrypt = resolve_pgp_params(PgpSendRequest {
            mode: "encrypt".into(),
            signature: None,
            ciphertext: Some(ARMORED.into()),
            micalg: None,
            signed_part: None,
            inline: false,
            files: vec![],
        })
        .unwrap();
        for pgp in [encrypt, sign(Some(PART)).unwrap()] {
            let message = inline_pgp_message(with_recipients(pgp)).unwrap();
            assert!(message.pgp.is_some());
            assert_eq!(message.attachments.len(), 4);
            let after = String::from_utf8(build_rfc822_bytes(&message, "<id@provider.example>").unwrap()).unwrap();
            assert!(after.contains("multipart/encrypted") || after.contains("multipart/signed"), "{after}");
        }
    }

    #[test]
    fn queued_inline_pgp_reads_back_from_the_outbox() {
        let pgp = inline("encrypt", ARMORED, vec![file("a.txt.pgp", "application/octet-stream", b"\x85\x01")]).unwrap();
        let json = serde_json::to_string(&pgp).unwrap();
        let back: PgpSendParams = serde_json::from_str(&json).unwrap();
        assert!(back.inline);
        assert_eq!(back.files.len(), 1);
        // Queued before inline PGP: PGP/MIME, as it was.
        let old: PgpSendParams =
            serde_json::from_str(r#"{"mode":"encrypt","signature":null,"ciphertext":"x","micalg":"pgp-sha256"}"#).unwrap();
        assert!(!old.inline && old.files.is_empty());
    }

    #[test]
    fn a_signed_part_is_kept_as_it_is() {
        assert_eq!(sign(Some(PART)).unwrap().signed_part.as_deref(), Some(PART));
        assert_eq!(sign(None).unwrap().signed_part, None);
    }

    #[test]
    fn a_signed_part_that_does_not_fit_is_refused() {
        for bad in [
            "Hello",                                              // no headers
            "Content-Type: text/plain\r\n\r\nGrüße",               // 8bit
            "Content-Type: text/plain\n\nHello",                    // LF only
        ] {
            assert!(sign(Some(bad)).is_err(), "{bad:?}");
        }
        let long = format!("Content-Type: text/plain\r\n\r\n{}", "x".repeat(999));
        assert!(sign(Some(&long)).is_err());
    }

    #[test]
    fn a_signed_part_has_content_headers_only() {
        // As pgp-body builds it: Content-*, folded lines too.
        let ok = "Content-Type: multipart/mixed;\r\n boundary=\"MIX\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n--MIX--\r\n";
        assert!(sign(Some(ok)).is_ok());
        // Nothing else inside the signature: no Subject, From, protected headers.
        for bad in [
            "Content-Type: text/plain\r\nSubject: Not what it says\r\n\r\nHello",
            "Content-Type: text/plain\r\nFrom: anna@example.com\r\n\r\nHello",
            "Content-Type: multipart/mixed; protected-headers=\"v1\"; boundary=\"MIX\"\r\n\r\n--MIX--",
        ] {
            assert!(sign(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_line_starting_from_is_written_as_46rom() {
        let message = SendableMessage {
            text_body: "Hi,\nFrom here on it is mine.\nFrom".into(),
            html_body: None,
            attachments: vec![],
            ..message_with_everything()
        };
        let part = String::from_utf8(body_part(&message, true).formatted()).unwrap();
        assert!(part.contains("\r\n=46rom here on it is mine."), "{part}");
        assert!(!part.contains("\nFrom "), "{part}");
        // Still at most 76 characters a line, the text unchanged.
        let long = format!("From {}", "x".repeat(70));
        let escaped = String::from_utf8(escape_from_lines(format!("Hi\r\n{long}\r\n").into_bytes())).unwrap();
        assert!(escaped.lines().all(|l| l.len() <= 76), "{escaped}");
        assert_eq!(escaped, format!("Hi\r\n=46rom =\r\n{}\r\n", "x".repeat(70)));
    }

    #[test]
    fn encrypt_ignores_a_signed_part() {
        let p = resolve_pgp_params(PgpSendRequest {
            mode: "encrypt".into(),
            signature: None,
            ciphertext: Some("ct".into()),
            micalg: None,
            signed_part: Some("anything".into()),
            inline: false,
            files: vec![],
        })
        .unwrap();
        assert_eq!(p.signed_part, None);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn recipients_from_mailto_links_are_plain_addresses() {
        assert_eq!(clean_recipient("mailto:anna@example.com"), "anna@example.com");
        assert_eq!(clean_recipient(" MAILTO:anna@example.com?subject=Hej "), "anna@example.com");
        assert_eq!(clean_recipient("Anna <mailto:anna@example.com>"), "Anna <anna@example.com>");
        assert_eq!(clean_recipient("Anna <anna@example.com>"), "Anna <anna@example.com>");
        assert_eq!(clean_recipient("anna@example.com"), "anna@example.com");
        assert_eq!(clean_recipient("mailto:"), "");
    }

    #[test]
    fn an_invalid_recipient_is_refused_with_its_address() {
        let mut req: SendRequest = serde_json::from_value(serde_json::json!({
            "to": ["mailto:anna@example.com", "  "], "cc": ["bob@example.com"], "subject": "Hi"
        }))
        .unwrap();
        clean_recipients(&mut req);
        assert_eq!(req.to, vec!["anna@example.com"]);
        assert!(validate_send_request(&req).is_ok());
        req.bcc = vec!["not an address".into()];
        let err = validate_send_request(&req).unwrap_err();
        assert_eq!(err.error_code(), "INVALID_RECIPIENT");
    }
    use super::*;
    use crate::smtp::error::SmtpError;

    #[test]
    fn send_errors_have_codes_for_the_client() {
        assert_eq!(send_error(SmtpError::AuthenticationFailed).error_code(), "SMTP_AUTH_FAILED");
        assert_eq!(
            send_error(SmtpError::ConnectionFailed(crate::error::ConnectError::TlsHandshake)).error_code(),
            "SERVER_TLS_FAILED"
        );
        let rejected = send_error(SmtpError::Rejected("554 5.7.1 relay denied".into()));
        assert_eq!(rejected.error_code(), "SEND_REJECTED");
        assert!(matches!(rejected, AppError::Coded { detail: Some(ref d), .. } if d == "554 5.7.1 relay denied"));
        assert_eq!(rejected.status_code(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(send_error(SmtpError::SendFailed("x".into())).error_code(), "SEND_FAILED");
    }

    #[test]
    fn validation_errors_have_codes() {
        let req: SendRequest = serde_json::from_value(serde_json::json!({
            "to": [], "cc": [], "bcc": [], "subject": "hi"
        }))
        .expect("request");
        assert_eq!(validate_send_request(&req).unwrap_err().error_code(), "NO_RECIPIENTS");
    }

    #[test]
    fn transient_send_failures_are_retryable() {
        assert!(is_retryable(&send_error(SmtpError::SendFailed("transient error (451): try again".into()))));
        assert!(is_retryable(&send_error(SmtpError::ConnectionFailed(crate::error::ConnectError::Timeout))));
    }

    #[test]
    fn permanent_rejections_and_auth_failures_are_not_retryable() {
        assert!(!is_retryable(&send_error(SmtpError::Rejected("permanent error (554): access denied".into()))));
        let bad = send_error(SmtpError::InvalidAddress("mailto:anna@example.com".into()));
        assert!(!is_retryable(&bad), "a bad address does not get better on retry");
        assert_eq!(bad.error_code(), "INVALID_RECIPIENT");
        assert!(!is_retryable(&send_error(SmtpError::AuthenticationFailed)));
    }
}
