//! Duplicate contacts and merging them (Contacts → Duplicates;
//! [`crate::contacts::duplicates`], [`crate::contacts::merge`]):
//!
//! - `GET /api/contacts/duplicates` → `{groups, dismissed, phone_country}`;
//!   `?count=1` → `{likely, possible}` (the Duplicates button's badge).
//! - `POST /api/contacts/duplicates/dismiss` `{members: [id, ...]}`: not
//!   duplicates (every pair remembered); `DELETE` with the same body undoes it.
//! - `POST /api/contacts/merge` `{members, survivor, token, fields?}` →
//!   `{id, survivor, removed}`. 409 `CONTACT_MERGE_STALE` when a member
//!   changed since the preview (`token`), `CONTACT_MERGE_NOT_OWN` for
//!   contacts of different address books (linked instead),
//!   `CONTACT_ADDRESS_TAKEN` when another contact has the main address. With
//!   one address-book contact, it is the `survivor` and the others are
//!   folded into it: the card is not changed at its server, the addresses,
//!   phone numbers and postal addresses chosen of theirs are kept on it in
//!   Rave only (`local_extra` of the contact). Two or more contacts of one
//!   address book (a group with `in_book`) are merged in that book
//!   ([`crate::contacts::book_merge::in_book`]): the `survivor` (one of its
//!   cards) is written and read back, then the others are deleted from the
//!   book; the answer adds `write: {id, kind: "merge", state, parts}`
//!   (`partial`: a delete was refused; Finish or Undo). 409
//!   `CONTACT_MERGE_READ_ONLY` for a book Rave cannot write to, 502
//!   `CONTACT_MERGE_WRITE` (`detail`: why) when the book refused the
//!   survivor's change (nothing deleted, not logged), `CONTACT_WRITE_BUSY`.
//! - `POST /api/contacts/link` `{members, primary?, token}` → `{id, person,
//!   primary, members}`: contacts of different address books (a group with
//!   `linkable`) linked as one person ([`crate::contacts::people`]); nothing
//!   is written to the address books. Logged with the merges (`kind`
//!   `link`) and undone the same way. `CONTACT_MERGE_STALE` as for a merge,
//!   `CONTACT_LINK_NOT_LINKABLE` for contacts not of two or more places.
//!   With `write`: `"fill"` (fill in both: each writable book's contact
//!   gets what the others have and it lacks, add only) or `"move"` (move
//!   into `primary`'s book: it gets what the others have, is read back, and
//!   the others of writable books are then deleted from theirs), the link is
//!   made and the writes after it ([`crate::contacts::book_merge`]); the
//!   answer adds `write: {id, kind, state, parts}` (`state` `partial`: some
//!   writes failed, each part says why; the link stands).
//!   `CONTACT_WRITE_BUSY` while another such run is going for the user.
//! - `POST /api/contacts/merges/{id}/finish`: go on with a `partial` link's
//!   writes, or a merge inside one address book → `{id, kind, state, parts}`.
//! - `DELETE /api/contacts/people/{id}`: unlink a person (its contacts shown
//!   on their own again); `PUT /api/contacts/people/{id}/primary`
//!   `{member}`: show the person as that contact.
//! - `GET /api/contacts/merge/preview?survivor=…&other=…` → a group as in
//!   `groups` for two contacts the user chose (dragged one onto the other,
//!   *Merge with…*), suggested or not; 404 when either is gone.
//! - `POST /api/contacts/merge/all` `{groups: [{members, token}], chosen?}`:
//!   *Merge all likely*, or the groups the user selected (`chosen`: true),
//!   one group after the other, each with the suggested fields and logged on
//!   its own (one `batch` id for the run). Any group is taken, likely or not
//!   (the token says it is the one the user saw); in *Merge all likely* one
//!   whose members disagree on a field is left for review, groups the user
//!   selected take the suggested value there. A group of different address
//!   books' contacts (`linkable`) is linked instead (`linked`: true, the
//!   suggested one shown). → `{batch, results: [{members, id?, survivor?,
//!   linked?, error?}]}`.
//! - `GET /api/contacts/merges` → `{merges}`: the last 30 days.
//! - `POST /api/contacts/merges/{id}/undo` `{mode?: "keep" | "restore"}`:
//!   without a mode, 409 `CONTACT_MERGE_CHANGED` when the contact that stayed
//!   was changed after the merge (the user chooses); `CONTACT_MERGE_LATER`
//!   when it was merged again (that merge is undone first);
//!   `CONTACT_UNDO_LATER` (`detail`: that log row's id) when a later merge
//!   or link of the same contacts is still in place (undone first). A link
//!   with writes takes out what it added and puts deleted contacts back in
//!   their books first (→ also `left`: contacts whose additions stay because
//!   their book is read-only now); 502 `CONTACT_WRITE_PARTIAL` when not
//!   every book could be changed back (nothing unlinked; undo again).
//! - `GET /api/contacts/chat-suggestions` → `{available, suggestions,
//!   dismissed, links}` ([`crate::contacts::chat_suggest`]): people in chats
//!   who look like a contact; `available` is false without chat (feature
//!   `matrix`, or no account connected). The count's `chat` is the number of
//!   people with a suggestion.
//! - `POST /api/contacts/chat-suggestions/link` `{links: [{user_id,
//!   contact_id, name?}]}`: *Link* and *Link all certain*, each link logged
//!   on its own (one `batch` id for the run) → `{batch, results: [{user_id,
//!   contact_id, id?, error?}]}`; `CHAT_LINK_LINKED` for a person linked
//!   since.
//! - `POST /api/contacts/chat-suggestions/dismiss` `{user_id, contact_id,
//!   name?}`: not the same (remembered); `DELETE` with the same body undoes it.
//! - `POST /api/contacts/chat-links/{id}/undo`: unlink again;
//!   `CHAT_LINK_CHANGED` when the person was linked to another contact since.
//! - `GET /api/contacts/settings` → `{phone_country: {chosen, guessed}}`;
//!   `PUT` `{phone_country: "46" | null}`: the default country calling code
//!   for numbers written without one (null: guessed from the contacts).

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;

use crate::auth::session::SessionState;
use crate::contacts::book_merge::{self, in_book, UndoFail, WriteError, WriteKind};
use crate::contacts::books::Books;
use crate::contacts::chat_suggest::{self, ChatPerson, LinkError, UndoLinkError};
use crate::contacts::duplicates;
use crate::contacts::merge::{self, MergeError, MergeInput, UndoError, UndoMode};
use crate::contacts::people::{self, LinkError as PersonLinkError, LinkInput};
use crate::db;
use crate::error::{codes, AppError};

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn internal(e: String) -> AppError {
    AppError::InternalError(format!("Database error: {e}"))
}

fn conflict(code: &'static str, message: &str) -> AppError {
    AppError::Status { status: StatusCode::CONFLICT, code, message: message.to_string() }
}

fn merge_refusal(e: MergeError) -> AppError {
    match e {
        MergeError::Stale => conflict(codes::CONTACT_MERGE_STALE, "These contacts changed since they were shown; review them again"),
        MergeError::NotOwn => conflict(codes::CONTACT_MERGE_NOT_OWN, "Two contacts of address books cannot be merged in Rave yet"),
        MergeError::Conflict => conflict(codes::CONTACT_MERGE_CONFLICT, "These contacts disagree on a field; review them"),
        MergeError::AddressTaken => conflict(codes::CONTACT_ADDRESS_TAKEN, "Another contact has that address"),
        MergeError::ReadOnly => conflict(codes::CONTACT_MERGE_READ_ONLY, "Rave cannot write to this address book; merge them where they are kept"),
        MergeError::Busy => write_refusal(WriteError::Busy),
        MergeError::Write(why) => AppError::Status {
            status: StatusCode::BAD_GATEWAY,
            code: codes::CONTACT_MERGE_WRITE,
            message: "The address book refused the change; nothing was deleted".to_string(),
        }
        .with_code(codes::CONTACT_MERGE_WRITE)
        .with_detail(why),
        MergeError::Invalid(m) => AppError::BadRequest(m),
        MergeError::Db(e) => internal(e),
    }
}

fn error_code(e: &MergeError) -> &'static str {
    match e {
        MergeError::Stale => codes::CONTACT_MERGE_STALE,
        MergeError::NotOwn => codes::CONTACT_MERGE_NOT_OWN,
        MergeError::Conflict => codes::CONTACT_MERGE_CONFLICT,
        MergeError::AddressTaken => codes::CONTACT_ADDRESS_TAKEN,
        MergeError::ReadOnly => codes::CONTACT_MERGE_READ_ONLY,
        MergeError::Busy => codes::CONTACT_WRITE_BUSY,
        MergeError::Write(_) => codes::CONTACT_MERGE_WRITE,
        MergeError::Invalid(_) => "BAD_REQUEST",
        MergeError::Db(_) => "INTERNAL_ERROR",
    }
}

#[derive(Deserialize)]
pub struct DuplicatesParams {
    #[serde(default)]
    pub count: Option<u8>,
}

/// `GET /api/contacts/duplicates[?count=1]`.
pub async fn duplicates_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Query(params): Query<DuplicatesParams>,
) -> Result<Response, AppError> {
    let view = db::pool::with_user_db(&pool, &session.user_hash, duplicates::view).await.map_err(internal)?;
    if params.count.unwrap_or(0) != 0 {
        let likely = view.groups.iter().filter(|g| g.likely).count();
        let people = chat_people(&session.user_hash).await.unwrap_or_default();
        let chat = db::pool::with_user_db(&pool, &session.user_hash, move |c| chat_suggest::count(c, &people)).await.map_err(internal)?;
        return Ok(Json(json!({ "likely": likely, "possible": view.groups.len() - likely, "chat": chat })).into_response());
    }
    Ok(Json(view).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembersBody {
    pub members: Vec<String>,
}

fn checked_members(members: &[String]) -> Result<(), AppError> {
    if members.len() < 2 || members.len() > merge::MAX_MEMBERS || members.iter().any(|m| m.is_empty() || m.len() > 100) {
        return Err(AppError::BadRequest(format!("Give 2 to {} contacts", merge::MAX_MEMBERS)));
    }
    Ok(())
}

async fn set_dismissed(session: &SessionState, pool: &Arc<db::pool::DbPoolManager>, members: Vec<String>, on: bool) -> Result<Response, AppError> {
    checked_members(&members)?;
    db::pool::with_user_db(pool, &session.user_hash, move |c| duplicates::set_dismissed(c, &members, on, now())).await.map_err(internal)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `POST /api/contacts/duplicates/dismiss`.
pub async fn dismiss_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<MembersBody>,
) -> Result<Response, AppError> {
    set_dismissed(&session, &pool, body.members, true).await
}

/// `DELETE /api/contacts/duplicates/dismiss`.
pub async fn undismiss_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<MembersBody>,
) -> Result<Response, AppError> {
    set_dismissed(&session, &pool, body.members, false).await
}

/// `POST /api/contacts/merge`.
pub async fn merge_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<MergeInput>,
) -> Result<Response, AppError> {
    checked_members(&body.members)?;
    // Two or more contacts of one address book: merged there.
    let ids = body.members.clone();
    let in_book = db::pool::with_user_db(&pool, &session.user_hash, move |c| {
        let mut members = Vec::new();
        for id in &ids {
            members.extend(db::contacts::get_contact(c, id)?);
        }
        Ok(in_book::applies(&members))
    })
    .await
    .map_err(internal)?;
    if in_book {
        let books = Books::global(&pool);
        let (done, report) = in_book::merge(&books, &pool, &session.user_hash, body, now()).await.map_err(merge_refusal)?;
        pool.stats().bump(&session.user_hash, crate::internal_stats::Key::ContactsMerged);
        forget_chat_names(&session.user_hash).await;
        let mut answer = serde_json::to_value(&done).map_err(|e| internal(e.to_string()))?;
        answer["write"] = serde_json::to_value(&report).map_err(|e| internal(e.to_string()))?;
        return Ok(Json(answer).into_response());
    }
    let done = db::pool::with_user_db(&pool, &session.user_hash, move |c| Ok(merge::merge(c, &body, None, now(), false)))
        .await
        .map_err(internal)?
        .map_err(merge_refusal)?;
    pool.stats().bump(&session.user_hash, crate::internal_stats::Key::ContactsMerged);
    Ok(Json(done).into_response())
}

fn link_refusal(e: PersonLinkError) -> AppError {
    match e {
        PersonLinkError::Stale => conflict(codes::CONTACT_MERGE_STALE, "These contacts changed since they were shown; review them again"),
        PersonLinkError::NotLinkable => conflict(codes::CONTACT_LINK_NOT_LINKABLE, "Only contacts of different address books are linked"),
        PersonLinkError::Invalid(m) => AppError::BadRequest(m),
        PersonLinkError::Db(e) => internal(e),
    }
}

fn link_error_code(e: &PersonLinkError) -> &'static str {
    match e {
        PersonLinkError::Stale => codes::CONTACT_MERGE_STALE,
        PersonLinkError::NotLinkable => codes::CONTACT_LINK_NOT_LINKABLE,
        PersonLinkError::Invalid(_) => "BAD_REQUEST",
        PersonLinkError::Db(_) => "INTERNAL_ERROR",
    }
}

fn write_refusal(e: WriteError) -> AppError {
    match e {
        WriteError::Link(e) => link_refusal(e),
        WriteError::Busy => conflict(codes::CONTACT_WRITE_BUSY, "Contacts are being written to their address books; wait until that is done"),
        WriteError::NotFound => AppError::NotFound("No such link".to_string()),
        WriteError::Gone => conflict(codes::CONTACT_MERGE_GONE, "Nothing left to finish, or too old"),
        WriteError::Invalid(m) => AppError::BadRequest(m),
        WriteError::Db(e) => internal(e),
    }
}

#[derive(Deserialize)]
pub struct LinkBody {
    #[serde(flatten)]
    pub input: LinkInput,
    /// Writes to the address books after linking (none: only linked).
    #[serde(default)]
    pub write: Option<WriteKind>,
}

/// `POST /api/contacts/link`.
pub async fn link_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<LinkBody>,
) -> Result<Response, AppError> {
    let LinkBody { input, write } = body;
    checked_members(&input.members)?;
    if input.primary.len() > 100 {
        return Err(AppError::BadRequest("Give a contact to show the person as".to_string()));
    }
    let Some(kind) = write else {
        let done = db::pool::with_user_db(&pool, &session.user_hash, move |c| Ok(people::link(c, &input, None, now())))
            .await
            .map_err(internal)?
            .map_err(link_refusal)?;
        forget_chat_names(&session.user_hash).await;
        return Ok(Json(done).into_response());
    };
    let books = Books::global(&pool);
    let (linked, report) = book_merge::link_and_write(&books, &pool, &session.user_hash, input, kind, now()).await.map_err(write_refusal)?;
    forget_chat_names(&session.user_hash).await;
    let mut answer = serde_json::to_value(&linked).map_err(|e| internal(e.to_string()))?;
    answer["write"] = serde_json::to_value(&report).map_err(|e| internal(e.to_string()))?;
    Ok(Json(answer).into_response())
}

/// `POST /api/contacts/merges/{id}/finish`.
pub async fn finish_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let books = Books::global(&pool);
    let report = book_merge::finish(&books, &pool, &session.user_hash, id, now()).await.map_err(write_refusal)?;
    forget_chat_names(&session.user_hash).await;
    Ok(Json(report).into_response())
}

/// `POST /api/contacts/merges/{id}/abandon`: give up an undo that did not finish.
pub async fn abandon_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    book_merge::abandon(&pool, &session.user_hash, id).await.map_err(write_refusal)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `DELETE /api/contacts/people/{id}`.
pub async fn unlink_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    if id.is_empty() || id.len() > 100 {
        return Err(AppError::BadRequest("Give a person".to_string()));
    }
    let gone = db::pool::with_user_db(&pool, &session.user_hash, move |c| people::unlink(c, &id)).await.map_err(internal)?;
    if !gone {
        return Err(AppError::NotFound("No such person".to_string()));
    }
    forget_chat_names(&session.user_hash).await;
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrimaryBody {
    pub member: String,
}

/// `PUT /api/contacts/people/{id}/primary`.
pub async fn primary_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
    Json(body): Json<PrimaryBody>,
) -> Result<Response, AppError> {
    if id.is_empty() || id.len() > 100 || body.member.is_empty() || body.member.len() > 100 {
        return Err(AppError::BadRequest("Give a person and one of its contacts".to_string()));
    }
    let done = db::pool::with_user_db(&pool, &session.user_hash, move |c| people::set_primary(c, &id, &body.member)).await.map_err(internal)?;
    if !done {
        return Err(AppError::NotFound("Not a contact of this person".to_string()));
    }
    forget_chat_names(&session.user_hash).await;
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
pub struct PreviewParams {
    pub survivor: String,
    pub other: String,
}

/// `GET /api/contacts/merge/preview`.
pub async fn preview_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Query(params): Query<PreviewParams>,
) -> Result<Response, AppError> {
    if [&params.survivor, &params.other].iter().any(|id| id.is_empty() || id.len() > 100) {
        return Err(AppError::BadRequest("Give two contacts".to_string()));
    }
    let group = db::pool::with_user_db(&pool, &session.user_hash, move |c| duplicates::preview(c, &params.survivor, &params.other)).await.map_err(internal)?;
    match group {
        Some(g) => Ok(Json(g).into_response()),
        None => Err(AppError::NotFound("No such contacts".to_string())),
    }
}

#[derive(Deserialize)]
pub struct BulkGroup {
    pub members: Vec<String>,
    pub token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BulkBody {
    pub groups: Vec<BulkGroup>,
    /// Groups the user selected: merged with the suggested values also where
    /// the members disagree (*Merge all likely* leaves those for review).
    #[serde(default)]
    pub chosen: bool,
}

/// A group of a bulk run merged or linked.
enum Done {
    Merged(merge::Merged),
    Linked(people::Linked),
}

enum Refused {
    Merge(MergeError),
    Link(PersonLinkError),
}

impl From<MergeError> for Refused {
    fn from(e: MergeError) -> Self {
        Refused::Merge(e)
    }
}

/// Most groups in one *Merge all likely* (or selected) run.
const MAX_BULK: usize = 500;

/// `POST /api/contacts/merge/all`: sequentially, each group in a
/// transaction of its own (and a log row of its own).
pub async fn merge_all_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<BulkBody>,
) -> Result<Response, AppError> {
    if body.groups.len() > MAX_BULK {
        return Err(AppError::BadRequest(format!("At most {MAX_BULK} groups at a time")));
    }
    for g in &body.groups {
        checked_members(&g.members)?;
    }
    let batch = uuid::Uuid::new_v4().to_string();
    let strict = !body.chosen;
    let mut results = Vec::new();
    let mut any_linked = false;
    for g in body.groups {
        let (members, token, run) = (g.members.clone(), g.token, batch.clone());
        let outcome = db::pool::with_user_db(&pool, &session.user_hash, move |c| {
            let mut loaded = Vec::new();
            for id in &members {
                match db::contacts::get_contact(c, id)? {
                    Some(contact) => loaded.push(contact),
                    None => return Ok(Err(MergeError::Stale.into())),
                }
            }
            // Contacts of different address books: linked, not merged.
            if people::linkable(&loaded) {
                let input = LinkInput { primary: duplicates::default_survivor(&loaded), members, token };
                return Ok(people::link(c, &input, Some(&run), now()).map(Done::Linked).map_err(Refused::Link));
            }
            let input = MergeInput { survivor: duplicates::default_survivor(&loaded), members, token, fields: None };
            Ok(merge::merge(c, &input, Some(&run), now(), strict).map(Done::Merged).map_err(Refused::Merge))
        })
        .await
        .map_err(internal)?;
        results.push(match outcome {
            Ok(Done::Merged(done)) => {
                pool.stats().bump(&session.user_hash, crate::internal_stats::Key::ContactsMerged);
                json!({ "members": g.members, "id": done.id, "survivor": done.survivor })
            }
            Ok(Done::Linked(done)) => {
                any_linked = true;
                json!({ "members": g.members, "id": done.id, "survivor": done.primary, "linked": true })
            }
            Err(Refused::Merge(e)) => json!({ "members": g.members, "error": error_code(&e) }),
            Err(Refused::Link(e)) => json!({ "members": g.members, "error": link_error_code(&e) }),
        });
    }
    if any_linked {
        forget_chat_names(&session.user_hash).await;
    }
    Ok(Json(json!({ "batch": batch, "results": results })).into_response())
}

/// `GET /api/contacts/merges`.
pub async fn merges_handler(Extension(session): Extension<SessionState>, Extension(pool): Extension<Arc<db::pool::DbPoolManager>>) -> Result<Response, AppError> {
    let merges = db::pool::with_user_db(&pool, &session.user_hash, |c| merge::recent(c, now())).await.map_err(internal)?;
    Ok(Json(json!({ "merges": merges })).into_response())
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UndoBody {
    #[serde(default)]
    pub mode: UndoMode,
}

/// `POST /api/contacts/merges/{id}/undo`.
pub async fn undo_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> Result<Response, AppError> {
    // The body is optional (no mode: ask).
    let mode = if body.iter().all(u8::is_ascii_whitespace) {
        UndoMode::Ask
    } else {
        serde_json::from_slice::<UndoBody>(&body).map_err(|e| AppError::BadRequest(format!("Invalid body: {e}")))?.mode
    };
    // A link that wrote to the address books, or a merge inside one: changed back there first.
    if db::pool::with_user_db(&pool, &session.user_hash, move |c| book_merge::needs_books(c, id)).await.map_err(internal)? {
        let books = Books::global(&pool);
        let done = if db::pool::with_user_db(&pool, &session.user_hash, move |c| in_book::is_in_book(c, id)).await.map_err(internal)? {
            in_book::undo(&books, &pool, &session.user_hash, id, mode, now()).await.map(|u| (u, Vec::new()))
        } else {
            book_merge::undo(&books, &pool, &session.user_hash, id, now()).await
        };
        forget_chat_names(&session.user_hash).await;
        return match done {
            Ok((undone, left)) => {
                let mut answer = serde_json::to_value(&undone).map_err(|e| internal(e.to_string()))?;
                answer["left"] = json!(left);
                Ok(Json(answer).into_response())
            }
            Err(UndoFail::Busy) => Err(write_refusal(WriteError::Busy)),
            Err(UndoFail::Partial(report)) => {
                let names: Vec<String> = report.parts.iter().filter(|p| !p.error.is_empty()).map(|p| p.name.clone()).collect();
                Err(AppError::Status {
                    status: StatusCode::BAD_GATEWAY,
                    code: codes::CONTACT_WRITE_PARTIAL,
                    message: "Not every address book could be changed back; try Undo again".to_string(),
                }
                .with_code(codes::CONTACT_WRITE_PARTIAL)
                .with_detail(names.join(", ")))
            }
            Err(UndoFail::Undo(e)) => Err(undo_refusal(e)),
        };
    }
    let done = db::pool::with_user_db(&pool, &session.user_hash, move |c| Ok(merge::undo(c, id, mode, now()))).await.map_err(internal)?;
    match done {
        Ok(undone) => Ok(Json(undone).into_response()),
        Err(e) => Err(undo_refusal(e)),
    }
}

fn undo_refusal(e: UndoError) -> AppError {
    match e {
        UndoError::NotFound => AppError::NotFound("No such merge".to_string()),
        UndoError::Gone => conflict(codes::CONTACT_MERGE_GONE, "This merge was undone already or is too old to undo"),
        UndoError::Changed => conflict(codes::CONTACT_MERGE_CHANGED, "The contact was changed after the merge"),
        UndoError::SurvivorGone(into) => conflict(codes::CONTACT_MERGE_LATER, "The contact was merged again or deleted; undo that first")
            .with_code(codes::CONTACT_MERGE_LATER)
            .with_detail(into.unwrap_or_default()),
        UndoError::AddressTaken => conflict(codes::CONTACT_ADDRESS_TAKEN, "Another contact has the address of a contact to restore"),
        UndoError::Later(later) => conflict(codes::CONTACT_UNDO_LATER, "A later merge or link of these contacts is still in place; undo that first")
            .with_code(codes::CONTACT_UNDO_LATER)
            .with_detail(later.to_string()),
        UndoError::NeedsBooks => internal("This link wrote to the address books".to_string()),
        UndoError::Db(e) => internal(e),
    }
}

// ---------------------------------------------------------------------------
// People in chats who look like a contact
// ---------------------------------------------------------------------------

/// The people of the user's direct chats, over every connected account;
/// `None` without chat.
#[cfg(feature = "matrix")]
async fn chat_people(user: &str) -> Option<Vec<ChatPerson>> {
    let clients = crate::matrix::global()?.all(user).await;
    if clients.is_empty() {
        return None;
    }
    let mut people = Vec::new();
    for c in clients {
        people.extend(c.meta.chat_people().await);
    }
    Some(people)
}

#[cfg(not(feature = "matrix"))]
async fn chat_people(_user: &str) -> Option<Vec<ChatPerson>> {
    None
}

/// Have chat show the new names at once (as `PUT /api/chat/links` does).
#[cfg(feature = "matrix")]
async fn forget_chat_names(user: &str) {
    if let Some(m) = crate::matrix::global() {
        for c in m.all(user).await {
            c.meta.forget_names().await;
        }
    }
}

#[cfg(not(feature = "matrix"))]
async fn forget_chat_names(_user: &str) {}

/// `GET /api/contacts/chat-suggestions`.
pub async fn chat_suggestions_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let people = chat_people(&session.user_hash).await;
    let view = db::pool::with_user_db(&pool, &session.user_hash, move |c| chat_suggest::view(c, people.as_deref(), now())).await.map_err(internal)?;
    Ok(Json(view).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPair {
    pub user_id: String,
    pub contact_id: String,
    #[serde(default)]
    pub name: String,
}

fn checked_pair(p: &ChatPair) -> Result<(), AppError> {
    if !db::chat_links::is_user_id(p.user_id.trim()) || p.contact_id.trim().is_empty() || p.contact_id.len() > 100 || p.name.len() > 1000 {
        return Err(AppError::BadRequest("Give a Matrix user ID and a contact".to_string()));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatLinksBody {
    pub links: Vec<ChatPair>,
}

/// `POST /api/contacts/chat-suggestions/link`: one after the other, each
/// link logged on its own.
pub async fn chat_link_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<ChatLinksBody>,
) -> Result<Response, AppError> {
    if body.links.is_empty() || body.links.len() > chat_suggest::MAX_LINKS {
        return Err(AppError::BadRequest(format!("Give 1 to {} links", chat_suggest::MAX_LINKS)));
    }
    for p in &body.links {
        checked_pair(p)?;
    }
    let batch = (body.links.len() > 1).then(|| uuid::Uuid::new_v4().to_string());
    let run = batch.clone();
    let results = db::pool::with_user_db(&pool, &session.user_hash, move |c| {
        let now = now();
        let mut out = Vec::new();
        for p in body.links {
            let (user_id, contact_id) = (p.user_id.trim().to_string(), p.contact_id.trim().to_string());
            out.push(match chat_suggest::link(c, &user_id, &contact_id, &p.name, run.as_deref(), now) {
                Ok(id) => json!({ "user_id": user_id, "contact_id": contact_id, "id": id }),
                Err(LinkError::Db(e)) => return Err(e),
                Err(e) => {
                    let code = match e {
                        LinkError::Linked => codes::CHAT_LINK_LINKED,
                        LinkError::NoContact => "NOT_FOUND",
                        _ => "BAD_REQUEST",
                    };
                    json!({ "user_id": user_id, "contact_id": contact_id, "error": code })
                }
            });
        }
        Ok(out)
    })
    .await
    .map_err(internal)?;
    forget_chat_names(&session.user_hash).await;
    Ok(Json(json!({ "batch": batch, "results": results })).into_response())
}

async fn set_chat_dismissed(session: &SessionState, pool: &Arc<db::pool::DbPoolManager>, p: ChatPair, on: bool) -> Result<Response, AppError> {
    checked_pair(&p)?;
    db::pool::with_user_db(pool, &session.user_hash, move |c| chat_suggest::set_dismissed(c, p.user_id.trim(), p.contact_id.trim(), &p.name, on, now()))
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `POST /api/contacts/chat-suggestions/dismiss`.
pub async fn chat_dismiss_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<ChatPair>,
) -> Result<Response, AppError> {
    set_chat_dismissed(&session, &pool, body, true).await
}

/// `DELETE /api/contacts/chat-suggestions/dismiss`.
pub async fn chat_undismiss_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<ChatPair>,
) -> Result<Response, AppError> {
    set_chat_dismissed(&session, &pool, body, false).await
}

/// `POST /api/contacts/chat-links/{id}/undo`.
pub async fn chat_link_undo_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let done = db::pool::with_user_db(&pool, &session.user_hash, move |c| Ok(chat_suggest::undo(c, id, now()))).await.map_err(internal)?;
    match done {
        Ok(()) => {
            forget_chat_names(&session.user_hash).await;
            Ok(Json(json!({ "ok": true })).into_response())
        }
        Err(UndoLinkError::NotFound) => Err(AppError::NotFound("No such link".to_string())),
        Err(UndoLinkError::Gone) => Err(conflict(codes::CONTACT_MERGE_GONE, "This link was undone already or is too old to undo")),
        Err(UndoLinkError::Changed) => Err(conflict(codes::CHAT_LINK_CHANGED, "The person was linked to another contact since")),
        Err(UndoLinkError::Db(e)) => Err(internal(e)),
    }
}

/// `GET /api/contacts/settings`.
pub async fn settings_handler(Extension(session): Extension<SessionState>, Extension(pool): Extension<Arc<db::pool::DbPoolManager>>) -> Result<Response, AppError> {
    let country = db::pool::with_user_db(&pool, &session.user_hash, |c| duplicates::phone_country(c, &duplicates::all_contacts(c)?)).await.map_err(internal)?;
    Ok(Json(json!({ "phone_country": country })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsBody {
    pub phone_country: Option<String>,
}

/// `PUT /api/contacts/settings`.
pub async fn put_settings_handler(
    Extension(session): Extension<SessionState>,
    Extension(pool): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<SettingsBody>,
) -> Result<Response, AppError> {
    let code = body.phone_country.map(|c| c.trim().trim_start_matches('+').to_string()).filter(|c| !c.is_empty());
    if code.as_deref().is_some_and(|c| !duplicates::valid_country(c)) {
        return Err(AppError::BadRequest("A country calling code is 1 to 3 digits, such as 46".to_string()).with_code(codes::INVALID_SETTING));
    }
    db::pool::with_user_db(&pool, &session.user_hash, move |c| duplicates::set_phone_country(c, code.as_deref())).await.map_err(internal)?;
    settings_handler(Extension(session), Extension(pool)).await
}

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::{Demo, Routes};
    use axum::http::Method;
    use axum::routing::{get, post, put, delete};

    Routes::new()
        .route("/contacts/duplicates", get(duplicates_handler))
        // Duplicates: the demo's own contacts merged, dismissed and undone.
        .route("/contacts/duplicates/dismiss", post(dismiss_handler).delete(undismiss_handler))
        .demo(Method::POST, Demo::Write)
        .demo(Method::DELETE, Demo::Write)
        .route("/contacts/merge", post(merge_handler))
        .demo(Method::POST, Demo::Write)
        .route("/contacts/merge/all", post(merge_all_handler))
        .demo(Method::POST, Demo::Write)
        .route("/contacts/link", post(link_handler))
        .demo(Method::POST, Demo::Write)
        .route("/contacts/people/{id}", delete(unlink_handler))
        .demo(Method::DELETE, Demo::Write)
        .route("/contacts/people/{id}/primary", put(primary_handler))
        .demo(Method::PUT, Demo::Write)
        .route("/contacts/merge/preview", get(preview_handler))
        .route("/contacts/merges", get(merges_handler))
        .route("/contacts/merges/{id}/undo", post(undo_handler))
        .demo(Method::POST, Demo::Write)
        .route("/contacts/merges/{id}/finish", post(finish_handler))
        .demo(Method::POST, Demo::Write)
        .route("/contacts/merges/{id}/abandon", post(abandon_handler))
        .demo(Method::POST, Demo::Write)
        .route("/contacts/settings", get(settings_handler).put(put_settings_handler))
        .demo(Method::PUT, Demo::Write)
        .route("/contacts/chat-suggestions", get(chat_suggestions_handler))
        .route("/contacts/chat-suggestions/link", post(chat_link_handler))
        .demo_capped(Method::POST, Demo::Write, "chat_contact_links", 100)
        .route(
            "/contacts/chat-suggestions/dismiss",
            post(chat_dismiss_handler).delete(chat_undismiss_handler),
        )
        .demo_capped(Method::POST, Demo::Write, "chat_link_dismissals", 100)
        .demo(Method::DELETE, Demo::Write)
        .route("/contacts/chat-links/{id}/undo", post(chat_link_undo_handler))
        .demo(Method::POST, Demo::Write)
        .authed()
}
