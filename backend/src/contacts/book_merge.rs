//! Linking contacts of different address books with writes to the books
//! (Contacts → Duplicates, *Link as one person*; issue #35): two choices in
//! the link dialog, both off unless chosen.
//!
//! - **Fill in both** ([`WriteKind::Fill`]): each writable book's contact
//!   gets the other contacts' email addresses, phone numbers and postal
//!   addresses it lacks, and their name, company and birthday where it has
//!   none. Add only: nothing is removed or overwritten; read-only books
//!   (and books of a service not set up here) are left as they are.
//! - **Move into one book** ([`WriteKind::Move`]): the contact chosen (its
//!   book must be writable) gets what the others have and it lacks, as
//!   above; it is read back from its server, and only when everything the
//!   others have is on it is each other contact deleted from its book. A
//!   contact of a read-only book, of the same book, or of Rave's own is
//!   never deleted: it stays linked.
//!
//! The contacts are linked first ([`people::link`]), so a run that stops
//! half-way still shows one person. What was written is kept on the link's
//! log row (`contact_merges.after`, `$.write`, a [`Record`]): each card's
//! additions (only those read back from its server), and for a move each
//! deleted contact's card as it was (its vCard, groups, chat links, star and
//! counts), kept for the undo window. A row whose writes did not all happen
//! is `partial`: [`finish`] goes on from where it stopped (additions are
//! computed again from the cards as they are, so a retry adds nothing
//! twice, and a contact already deleted is not deleted again).
//!
//! [`undo`] takes out of each card exactly what was added (what is still
//! there), puts every deleted contact back in its book (CardDAV: at its old
//! path, as it was; Google: a new person, with a new resource name, given
//! the contact's old id in Rave so chat links, groups and merges still name
//! it), then unlinks as [`people::undo_link`] does. An undo that cannot
//! finish leaves the row as it is and can be tried again.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::address_books::{self, BookOwner};
use super::books::{card_place, Back, Books, CardPlace, Carried};
use super::duplicates;
use super::merge::{UndoError, Undone};
use super::people::{self, LinkError, LinkInput, Linked};
use super::vcard::{Fields, MAX_ENTRIES};
use crate::calendar::caldav_accounts::edit::EditError;
use crate::db;
use crate::db::contacts::{Contact, Entry, LocalExtra, PostalAddress};

/// Which writes a link makes, or (`Merge`) a merge inside one address
/// book made ([`in_book`]; not a choice of a link).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteKind {
    Fill,
    Move,
    Merge,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WriteError {
    Link(LinkError),
    /// Another write of these contacts is running for the user.
    Busy,
    NotFound,
    /// Nothing left to finish (done or undone), or too old.
    Gone,
    Invalid(String),
    Db(String),
}

impl From<String> for WriteError {
    fn from(e: String) -> Self {
        WriteError::Db(e)
    }
}

#[derive(Debug)]
pub enum UndoFail {
    Undo(UndoError),
    Busy,
    /// Not everything could be changed back (each part says why); nothing
    /// was unlinked. Undo again to go on.
    Partial(Report),
}

impl From<String> for UndoFail {
    fn from(e: String) -> Self {
        UndoFail::Undo(UndoError::Db(e))
    }
}

// ---------------------------------------------------------------------------
// What a card lacks, and what was added
// ---------------------------------------------------------------------------

/// Values added to a card (and taken out again by an undo).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Added {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<PostalAddress>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub birthday: String,
}

impl Added {
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// How many values.
    pub fn count(&self) -> usize {
        self.emails.len() + self.phones.len() + self.addresses.len() + [&self.name, &self.company, &self.birthday].iter().filter(|s| !s.is_empty()).count()
    }

    fn extend(&mut self, more: Added) {
        self.emails.extend(more.emails);
        self.phones.extend(more.phones);
        self.addresses.extend(more.addresses);
        for (mine, theirs) in [(&mut self.name, more.name), (&mut self.company, more.company), (&mut self.birthday, more.birthday)] {
            if mine.is_empty() {
                *mine = theirs;
            }
        }
    }
}

fn email_key(v: &str) -> String {
    v.trim().to_lowercase()
}

fn digits(v: &str) -> String {
    v.chars().filter(char::is_ascii_digit).collect()
}

/// Two phone numbers are one however written (`country`: the calling code
/// of numbers written without one, as Duplicates uses).
fn same_number(a: &str, b: &str, country: Option<&str>) -> bool {
    match (duplicates::phone(a, country), duplicates::phone(b, country)) {
        (Some(x), Some(y)) => duplicates::same_phone(&x, &y),
        _ => {
            let (x, y) = (digits(a), digits(b));
            if x.is_empty() || y.is_empty() { a.trim().eq_ignore_ascii_case(b.trim()) } else { x == y }
        }
    }
}

fn address_key(a: &PostalAddress) -> String {
    [&a.street, &a.postal_code, &a.city, &a.region, &a.country]
        .iter()
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase())
        .collect::<Vec<_>>()
        .join("|")
}

fn same_text(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// What `card` lacks of `others`' values: email addresses, phone numbers and
/// postal addresses it does not have (each once), and their name, company
/// and birthday where it has none. `capped`: no more entries than a card
/// takes ([`MAX_ENTRIES`]); uncapped it says what is still missing.
pub(crate) fn missing(card: &Fields, others: &[Fields], country: Option<&str>, capped: bool) -> Added {
    let room = |have: usize| !capped || have < MAX_ENTRIES;
    let mut a = Added::default();
    for o in others {
        for e in o.emails.iter().filter(|e| !e.value.trim().is_empty()) {
            let k = email_key(&e.value);
            if !card.emails.iter().chain(&a.emails).any(|x| email_key(&x.value) == k) && room(card.emails.len() + a.emails.len()) {
                a.emails.push(e.clone());
            }
        }
        for p in o.phones.iter().filter(|p| !p.value.trim().is_empty()) {
            if !card.phones.iter().chain(&a.phones).any(|x| same_number(&x.value, &p.value, country)) && room(card.phones.len() + a.phones.len()) {
                a.phones.push(p.clone());
            }
        }
        for ad in o.addresses.iter().filter(|a| !a.is_empty()) {
            let k = address_key(ad);
            if !card.addresses.iter().chain(&a.addresses).any(|x| address_key(x) == k) && room(card.addresses.len() + a.addresses.len()) {
                a.addresses.push(ad.clone());
            }
        }
        for (have, add, theirs) in [(&card.name, &mut a.name, &o.name), (&card.company, &mut a.company, &o.company), (&card.birthday, &mut a.birthday, &o.birthday)] {
            if have.trim().is_empty() && add.is_empty() && !theirs.trim().is_empty() {
                *add = theirs.trim().to_string();
            }
        }
    }
    a
}

/// `card` with `a` added (after its own entries).
pub(crate) fn with_added(card: &Fields, a: &Added) -> Fields {
    let mut f = card.clone();
    f.emails.extend(a.emails.iter().cloned());
    f.phones.extend(a.phones.iter().cloned());
    f.addresses.extend(a.addresses.iter().cloned());
    for (mine, add) in [(&mut f.name, &a.name), (&mut f.company, &a.company), (&mut f.birthday, &a.birthday)] {
        if mine.is_empty() {
            *mine = add.clone();
        }
    }
    f
}

/// The part of `a` that `card` has (read back from its server).
pub(crate) fn kept(card: &Fields, a: &Added, country: Option<&str>) -> Added {
    Added {
        emails: a.emails.iter().filter(|e| card.emails.iter().any(|x| email_key(&x.value) == email_key(&e.value))).cloned().collect(),
        phones: a.phones.iter().filter(|p| card.phones.iter().any(|x| same_number(&x.value, &p.value, country))).cloned().collect(),
        addresses: a.addresses.iter().filter(|ad| card.addresses.iter().any(|x| address_key(x) == address_key(ad))).cloned().collect(),
        name: if same_text(&card.name, &a.name) { a.name.clone() } else { String::new() },
        company: if same_text(&card.company, &a.company) { a.company.clone() } else { String::new() },
        birthday: if !a.birthday.is_empty() && card.birthday == a.birthday { a.birthday.clone() } else { String::new() },
    }
}

/// `card` without what `a` added: its entries taken out, and a name,
/// company or birthday cleared if it is still the one added.
pub(crate) fn without(card: &Fields, a: &Added, country: Option<&str>) -> Fields {
    let mut f = card.clone();
    f.emails.retain(|x| !a.emails.iter().any(|e| email_key(&e.value) == email_key(&x.value)));
    f.phones.retain(|x| !a.phones.iter().any(|p| same_number(&x.value, &p.value, country)));
    f.addresses.retain(|x| !a.addresses.iter().any(|ad| address_key(ad) == address_key(x)));
    if !a.name.is_empty() && same_text(&f.name, &a.name) {
        f.name.clear();
    }
    if !a.company.is_empty() && same_text(&f.company, &a.company) {
        f.company.clear();
    }
    if !a.birthday.is_empty() && f.birthday == a.birthday {
        f.birthday.clear();
    }
    f
}

/// A contact's fields as Rave shows them (also what it keeps in Rave only).
fn shown_fields(c: &Contact) -> Fields {
    Fields {
        name: c.name.clone(),
        emails: std::iter::once(Entry { value: c.email.clone(), kind: c.email_kind.clone() }).chain(c.emails.iter().cloned()).filter(|e| !e.value.is_empty()).collect(),
        phones: c.phones.clone(),
        company: c.company.clone(),
        notes: String::new(),
        birthday: c.birthday.clone(),
        addresses: c.addresses.clone(),
    }
    .cleaned()
}

// ---------------------------------------------------------------------------
// The record on the log row
// ---------------------------------------------------------------------------

/// What a link with writes did, on its log row (`after.write`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    kind: WriteKind,
    parts: Vec<Part>,
    /// What a move changed of the contact moved into, in Rave.
    #[serde(default)]
    target: TargetSnap,
    /// A merge inside one address book: the merged card and how far it got.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_book: Option<in_book::Written>,
    /// An undo started and did not finish: some of it is changed back
    /// already. The row and its kept cards stay (also past the undo window)
    /// until the undo is tried again and finishes; it is not finished.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    undoing: bool,
}

/// SQL: whether a log row's writes have an undo that did not finish
/// ([`Record::undoing`]).
pub(crate) const UNDOING_SQL: &str = "COALESCE(CASE WHEN json_valid(after) THEN json_extract(after, '$.write.undoing') END, 0) = 1";

/// Whether a log row's `after` has an undo that did not finish.
pub(crate) fn undoing(after: &str) -> bool {
    record_of(after).is_some_and(|r| r.undoing)
}

/// A member of the link and what happened to it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Part {
    id: String,
    name: String,
    #[serde(default)]
    book: Option<i64>,
    #[serde(default)]
    book_name: String,
    /// `write` (a card written to: filled in, or moved into), `move` (a
    /// contact to delete from its book) or `link` (left as it is, `why`).
    role: String,
    /// `read_only`, `same_book`, `rave` (Rave's own) or `no_service`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    why: String,
    /// `write`: what was added to its card.
    #[serde(default, skip_serializing_if = "Added::is_empty")]
    added: Added,
    /// `move`: `pending`, `deleting` (its DELETE sent: whether it was made
    /// is known when the card is read again), `deleted`, `restored` or
    /// `gone` (deleted at its server meanwhile: nothing to move or put back).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    state: String,
    /// `move`: the card as it was before it was deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<KeptCard>,
    /// A merge inside one book: the card's etag and vCard as the user saw
    /// them. One changed at its server since is not written over or
    /// deleted (its `error` is `changed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shown: Option<(Option<String>, String)>,
    /// `move`: what Rave does not read of its card, carried to the contact
    /// it went to before it was deleted (taken out again by an undo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    carried: Option<Carried>,
    /// Why the last try did not do this part (`conflict`, `read_only`,
    /// `not_found`, `gone`, `not_kept`, `too_many`, `server:<code>`...).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    error: String,
}

/// A deleted contact as it was, to put back.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct KeptCard {
    href: String,
    path: String,
    /// The vCard (a Google person as Rave keeps it); emptied after the undo window.
    raw: String,
    google: bool,
    groups: Vec<String>,
    /// Chat people linked to it (Matrix IDs), now linked to the contact moved into.
    links: Vec<String>,
    favourite: bool,
    count: i64,
    last_contacted: Option<String>,
    local_extra: Option<String>,
    /// A Google person as it was, whole (made again from it on an undo);
    /// emptied with `raw`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    person: Option<Value>,
    /// An undo is making it again under this mark (a Google person): a try
    /// again looks for the one made before making another.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    making: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TargetSnap {
    /// Groups it got from the deleted contacts.
    #[serde(default)]
    groups_added: Vec<String>,
    /// Starred in Rave by the move.
    #[serde(default)]
    starred: bool,
    /// Its count and last-contacted date before the move took the larger.
    #[serde(default)]
    counts: Option<(i64, Option<String>)>,
}

impl Record {
    fn failed(&self) -> bool {
        // A merge inside one book: the contact that stays not written yet.
        self.parts.iter().any(|p| !p.error.is_empty() || (matches!(p.role.as_str(), "move" | "write") && matches!(p.state.as_str(), "pending" | "deleting")))
    }

    fn write_part(&self) -> Option<&Part> {
        self.parts.iter().find(|p| p.role == "write")
    }
}

/// A part as the browser sees it.
#[derive(Debug, Clone, Serialize)]
pub struct PartView {
    pub id: String,
    pub name: String,
    pub book: Option<i64>,
    pub book_name: String,
    pub role: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// How many values were added to its card (and are there to undo).
    pub added: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// A link's writes as listed under Recent merges.
#[derive(Debug, Clone, Serialize)]
pub struct WriteView {
    pub kind: WriteKind,
    pub parts: Vec<PartView>,
    /// An undo was started and did not finish (undo again).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub undoing: bool,
}

impl WriteView {
    /// The name a part had (for a contact deleted by the move).
    pub fn name_of(&self, id: &str) -> Option<String> {
        self.parts.iter().find(|p| p.id == id).map(|p| p.name.clone())
    }
}

/// What a run did: the log row, `done` or `partial`, each part.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub id: i64,
    pub kind: WriteKind,
    pub state: String,
    pub parts: Vec<PartView>,
}

fn part_views(r: &Record) -> Vec<PartView> {
    r.parts
        .iter()
        .map(|p| PartView {
            id: p.id.clone(),
            name: p.name.clone(),
            book: p.book,
            book_name: p.book_name.clone(),
            role: p.role.clone(),
            why: p.why.clone(),
            added: p.added.count(),
            state: p.state.clone(),
            error: p.error.clone(),
        })
        .collect()
}

fn report(id: i64, r: &Record) -> Report {
    Report { id, kind: r.kind, state: if r.failed() { "partial" } else { "done" }.into(), parts: part_views(r) }
}

fn record_of(after: &str) -> Option<Record> {
    let v: Value = serde_json::from_str(after).ok()?;
    serde_json::from_value(v.get("write")?.clone()).ok()
}

/// A link log row's writes, for Recent merges (`None`: a plain link).
pub fn view(after: &str) -> Option<WriteView> {
    record_of(after).map(|r| WriteView { kind: r.kind, parts: part_views(&r), undoing: r.undoing })
}

/// Whether log row `id` wrote to the address books (undone with [`undo`]).
pub(crate) fn needs_books(conn: &Connection, id: i64) -> Result<bool, String> {
    let row: Option<(String, String)> =
        conn.query_row("SELECT kind, after FROM contact_merges WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())?;
    Ok(match row {
        Some((kind, _)) if kind == "move" => true,
        Some((_, after)) => record_of(&after).is_some_and(|r| r.kind == WriteKind::Merge || r.parts.iter().any(|p| !p.added.is_empty())),
        None => false,
    })
}

/// The cards moves deleted before `before` (older than the undo window)
/// are forgotten, except those of a row whose undo did not finish.
pub(crate) fn forget_old_cards(conn: &Connection, before: i64) -> Result<(), String> {
    let rows: Vec<(i64, String)> = {
        let mut st = conn
            .prepare("SELECT id, after FROM contact_merges WHERE kind IN ('move', 'merge') AND created_at < ?1 AND after LIKE '%\"raw\":\"_%'")
            .map_err(|e| e.to_string())?;
        st.query_map([before], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.collect::<Result<_, _>>().map_err(|e| e.to_string())?
    };
    for (id, after) in rows {
        let Some(mut r) = record_of(&after).filter(|r| !r.undoing) else { continue };
        for p in &mut r.parts {
            if let Some(c) = &mut p.card {
                c.raw.clear();
                c.person = None;
            }
        }
        store(conn, id, &r)?;
    }
    Ok(())
}

/// Write the record (and the row's state from it).
fn store(conn: &Connection, id: i64, r: &Record) -> Result<(), String> {
    let state = if r.failed() { "partial" } else { "done" };
    conn.execute(
        "UPDATE contact_merges SET after = json_set(after, '$.write', json(?2)), state = CASE WHEN state IN ('undone', 'abandoned') THEN state ELSE ?3 END WHERE id = ?1",
        params![id, serde_json::to_string(r).map_err(|e| e.to_string())?, state],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

async fn save(pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &Record) -> Result<(), String> {
    let r = r.clone();
    db::pool::with_user_db(pool, user, move |c| store(c, id, &r)).await
}

/// Why a write did not happen, as a part's `error`.
fn code(e: &EditError) -> String {
    match e {
        EditError::NotFound => "not_found".into(),
        EditError::ReadOnly => "read_only".into(),
        EditError::Conflict => "conflict".into(),
        EditError::NotOrganizer | EditError::Invalid(_) => "invalid".into(),
        EditError::Server(f) => format!("server:{}", f.code),
        EditError::Internal(_) => "internal".into(),
    }
}

// ---------------------------------------------------------------------------
// One run at a time per user
// ---------------------------------------------------------------------------

static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

struct Running(String);

impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut b) = BUSY.lock() {
            b.remove(&self.0);
        }
    }
}

/// The user's run (`None`: one is going). Keyed by the database pool too,
/// so that servers in one process (tests) do not hold each other up.
fn running(pool: &db::pool::DbPoolManager, user: &str) -> Option<Running> {
    let key = format!("{:p}:{user}", pool);
    let mut b = BUSY.lock().ok()?;
    b.insert(key.clone()).then_some(Running(key))
}

// ---------------------------------------------------------------------------
// Link with writes
// ---------------------------------------------------------------------------

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

fn book_name(conn: &Connection, book: i64) -> Result<String, String> {
    conn.query_row("SELECT name FROM card_books WHERE id = ?1", [book], |r| r.get(0)).optional().map_err(sql).map(Option::unwrap_or_default)
}

/// Who does what (see the module docs), before anything is written.
/// `serves`: whether Rave can write to (Google, CardDAV) books here.
fn plan(conn: &Connection, ids: &[String], primary: &str, kind: WriteKind, serves: (bool, bool)) -> Result<Result<(Record, String), WriteError>, String> {
    let mut members = Vec::new();
    for id in ids {
        match db::contacts::get_contact(conn, id)? {
            Some(c) => members.push(c),
            None => return Ok(Err(WriteError::Link(LinkError::Stale))),
        }
    }
    let primary = if primary.is_empty() { duplicates::default_survivor(&members) } else { primary.to_string() };
    let mut parts = Vec::new();
    let mut places = Vec::new();
    for c in &members {
        let place = card_place(conn, &c.id)?;
        let mut p = Part { id: c.id.clone(), name: if c.name.is_empty() { c.email.clone() } else { c.name.clone() }, book: place.as_ref().map(|p| p.book), ..Part::default() };
        if let Some(b) = p.book {
            p.book_name = book_name(conn, b)?;
        }
        let served = |o: BookOwner| match o {
            BookOwner::Google(_) => serves.0,
            BookOwner::CalDav(_) => serves.1,
        };
        p.why = match &place {
            None => "rave",
            Some(pl) if !pl.can_write => "read_only",
            Some(pl) if !served(pl.owner) => "no_service",
            Some(_) => "",
        }
        .into();
        parts.push(p);
        places.push(place);
    }
    match kind {
        WriteKind::Fill => {
            if parts.iter().all(|p| !p.why.is_empty()) {
                return Ok(Err(WriteError::Invalid("None of these address books can be written to".into())));
            }
            for p in &mut parts {
                p.role = if p.why.is_empty() { "write" } else { "link" }.into();
            }
        }
        WriteKind::Merge => return Ok(Err(WriteError::Invalid("Contacts of one address book are merged, not linked".into()))),
        WriteKind::Move => {
            let Some(i) = parts.iter().position(|p| p.id == primary) else { return Ok(Err(WriteError::Invalid("Choose one of these contacts".into()))) };
            if !parts[i].why.is_empty() {
                return Ok(Err(WriteError::Invalid("Choose a contact of an address book Rave can write to, to move the others into".into())));
            }
            let into_book = parts[i].book;
            for (n, p) in parts.iter_mut().enumerate() {
                if n == i {
                    p.role = "write".into();
                } else if p.why.is_empty() && p.book == into_book {
                    (p.role, p.why) = ("link".into(), "same_book".into());
                } else if p.why.is_empty() {
                    (p.role, p.state) = ("move".into(), "pending".into());
                } else {
                    p.role = "link".into();
                }
            }
        }
    }
    Ok(Ok((Record { kind, parts, target: TargetSnap::default(), in_book: None, undoing: false }, primary)))
}

/// Link contacts of different address books (as [`people::link`]) and make
/// the writes `kind` says (see the module docs). The link stands also when
/// a write fails: the report says which (`partial`), and [`finish`] goes on.
pub async fn link_and_write(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, input: LinkInput, kind: WriteKind, now: i64) -> Result<(Linked, Report), WriteError> {
    let _running = running(pool, user).ok_or(WriteError::Busy)?;
    let (ids, primary) = (input.members.clone(), input.primary.clone());
    let serves = (books.serves(BookOwner::Google(0)), books.serves(BookOwner::CalDav(0)));
    let (mut record, primary) = db::pool::with_user_db(pool, user, move |c| plan(c, &ids, &primary, kind, serves)).await??;
    let link_input = LinkInput { primary, ..input };
    let linked = db::pool::with_user_db(pool, user, move |c| Ok(people::link(c, &link_input, None, now))).await?.map_err(WriteError::Link)?;
    let id = linked.id;
    let first = record.clone();
    db::pool::with_user_db(pool, user, move |c| {
        if kind == WriteKind::Move {
            c.execute("UPDATE contact_merges SET kind = 'move' WHERE id = ?1", [id]).map_err(sql)?;
        }
        store(c, id, &first)
    })
    .await?;
    run(books, pool, user, id, &mut record).await?;
    Ok((linked, report(id, &record)))
}

/// Give up an undo that did not finish (the user chose so, under Recent
/// merges): what it changed back stays changed back, what it did not stays
/// as the merge or move left it. The kept cards are forgotten and the row is
/// `abandoned` (listed, not undone or finished any more; pruned with the
/// others). Only a row whose undo did not finish.
pub async fn abandon(pool: &db::pool::DbPoolManager, user: &str, id: i64) -> Result<(), WriteError> {
    let _running = running(pool, user).ok_or(WriteError::Busy)?;
    db::pool::with_user_db(pool, user, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        let after: Option<String> = tx
            .query_row("SELECT after FROM contact_merges WHERE id = ?1 AND kind IN ('link', 'move', 'merge') AND state = 'partial'", [id], |r| r.get(0))
            .optional()
            .map_err(sql)?;
        let Some(mut r) = after.as_deref().and_then(record_of) else { return Ok(Err(WriteError::NotFound)) };
        if !r.undoing {
            return Ok(Err(WriteError::Invalid("Only an undo that did not finish can be given up".into())));
        }
        r.undoing = false;
        for p in &mut r.parts {
            p.shown = None;
            if let Some(k) = &mut p.card {
                k.raw.clear();
                k.person = None;
            }
        }
        if let Some(w) = &mut r.in_book {
            w.forget_cards();
        }
        store(&tx, id, &r)?;
        tx.execute("UPDATE contact_merges SET state = 'abandoned' WHERE id = ?1", [id]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(Ok(()))
    })
    .await?
}

/// Go on with a link's writes that did not all happen (a `partial` row).
pub async fn finish(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, now: i64) -> Result<Report, WriteError> {
    let _running = running(pool, user).ok_or(WriteError::Busy)?;
    let row: Option<(String, i64, String)> = db::pool::with_user_db(pool, user, move |c| {
        c.query_row("SELECT state, created_at, after FROM contact_merges WHERE id = ?1 AND kind IN ('link', 'move', 'merge')", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(sql)
    })
    .await?;
    let (state, created_at, after) = row.ok_or(WriteError::NotFound)?;
    let mut record = record_of(&after).ok_or(WriteError::NotFound)?;
    if state != "partial" || created_at < now - super::merge::KEEP_SECS {
        return Err(WriteError::Gone);
    }
    if record.undoing {
        return Err(WriteError::Invalid("An undo of this was started: undo it again to finish".into()));
    }
    if record.kind == WriteKind::Merge {
        in_book::run(books, pool, user, id, &mut record).await?;
    } else {
        run(books, pool, user, id, &mut record).await?;
    }
    Ok(report(id, &record))
}

async fn run(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record) -> Result<(), String> {
    for p in &mut r.parts {
        p.error.clear();
    }
    match r.kind {
        WriteKind::Fill => run_fill(books, pool, user, id, r).await?,
        WriteKind::Move => run_move(books, pool, user, id, r).await?,
        WriteKind::Merge => return in_book::run(books, pool, user, id, r).await,
    }
    save(pool, user, id, r).await?;
    tracing::info!(link = id, failed = r.failed(), "Contacts linked with writes to their address books");
    Ok(())
}

/// The contacts and cards of `ids` as stored now, and the calling code for
/// numbers written without one.
type Loaded = (Vec<(String, Option<Contact>, Option<CardPlace>)>, Option<String>);

async fn load(pool: &db::pool::DbPoolManager, user: &str, ids: Vec<String>) -> Result<Loaded, String> {
    db::pool::with_user_db(pool, user, move |c| {
        let mut out = Vec::new();
        for id in ids {
            let contact = db::contacts::get_contact(c, &id)?;
            let place = card_place(c, &id)?;
            out.push((id, contact, place));
        }
        let country = duplicates::phone_country(c, &duplicates::all_contacts(c)?)?.effective().map(str::to_string);
        Ok((out, country))
    })
    .await
}

/// Add `add` to `id`'s card (`had`: as its server has it), read it back,
/// and keep in `part` what is there now. `Err`: the part's error.
async fn add_to(books: &Books<'_>, user: &str, id: &str, had: &Fields, add: &Added, country: Option<&str>, part: &mut Part) -> Result<Fields, String> {
    if let Err(e) = books.update(user, id, &with_added(had, add)).await {
        return Err(code(&e));
    }
    match books.reread(user, id).await {
        Ok(Some(now)) => {
            let fields = now.fields();
            let got = kept(&fields, add, country);
            let short = got.count() < add.count();
            part.added.extend(got);
            if short { Err("not_kept".into()) } else { Ok(fields) }
        }
        Ok(None) => Err("gone".into()),
        Err(e) => {
            // Written but not read back: taken as added, so an undo takes it out.
            part.added.extend(add.clone());
            Err(code(&e))
        }
    }
}

async fn run_fill(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record) -> Result<(), String> {
    // Each book's card as its server has it now (read-only ones too: what
    // they have is added to the others).
    for p in r.parts.iter_mut().filter(|p| p.book.is_some()) {
        match books.reread(user, &p.id).await {
            Ok(Some(_)) => {}
            Ok(None) => p.error = "gone".into(),
            Err(e) if p.role == "write" => p.error = code(&e),
            Err(_) => {}
        }
    }
    let ids: Vec<String> = r.parts.iter().map(|p| p.id.clone()).collect();
    let (loaded, country) = load(pool, user, ids).await?;
    // What every contact has, before any is written to.
    let shown: Vec<(String, Fields)> = loaded.iter().filter_map(|(id, c, _)| c.as_ref().map(|c| (id.clone(), shown_fields(c)))).collect();
    for (n, (cid, _, place)) in loaded.iter().enumerate() {
        let p = &mut r.parts[n];
        if p.role != "write" || !p.error.is_empty() {
            continue;
        }
        let Some(place) = place else {
            p.error = "gone".into();
            continue;
        };
        let others: Vec<Fields> = shown.iter().filter(|(o, _)| o != cid).map(|(_, f)| f.clone()).collect();
        let had = place.fields();
        let add = missing(&had, &others, country.as_deref(), true);
        if add.is_empty() {
            continue;
        }
        if let Err(e) = add_to(books, user, cid, &had, &add, country.as_deref(), p).await {
            p.error = e;
        }
        save(pool, user, id, r).await?;
    }
    Ok(())
}

async fn run_move(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record) -> Result<(), String> {
    let Some(into) = r.write_part().map(|p| p.id.clone()) else { return Ok(()) };
    let at = |r: &Record, id: &str| r.parts.iter().position(|p| p.id == id).unwrap_or_default();
    let into_n = at(r, &into);
    let pending: Vec<String> = r.parts.iter().filter(|p| p.role == "move" && matches!(p.state.as_str(), "pending" | "deleting")).map(|p| p.id.clone()).collect();
    if pending.is_empty() {
        return Ok(());
    }
    // Fresh copies: the contact moved into, and the ones to delete.
    match books.reread(user, &into).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            r.parts[into_n].error = "gone".into();
            return Ok(());
        }
        Err(e) => {
            r.parts[into_n].error = code(&e);
            return Ok(());
        }
    }
    let mut active = Vec::new();
    for m in &pending {
        let n = at(r, m);
        match books.reread(user, m).await {
            Ok(Some(_)) => active.push(m.clone()),
            Ok(None) => r.parts[n].state = absent(&r.parts[n]).into(),
            Err(e) => r.parts[n].error = code(&e),
        }
    }
    if active.is_empty() {
        return Ok(());
    }
    let mut ids = vec![into.clone()];
    ids.extend(active.iter().cloned());
    let (loaded, country) = load(pool, user, ids).await?;
    let country = country.as_deref();
    let Some(place) = loaded[0].2.clone() else {
        r.parts[into_n].error = "gone".into();
        return Ok(());
    };
    let google_into = matches!(place.owner, BookOwner::Google(_));
    let sources: Vec<Fields> = loaded[1..].iter().filter_map(|(_, c, _)| c.as_ref().map(shown_fields)).collect();
    let mut have = place.fields();
    let add = missing(&have, &sources, country, true);
    if !add.is_empty() {
        match add_to(books, user, &into, &have, &add, country, &mut r.parts[into_n]).await {
            Ok(now) => have = now,
            Err(e) => {
                r.parts[into_n].error = e;
                save(pool, user, id, r).await?;
                return Ok(());
            }
        }
        save(pool, user, id, r).await?;
    }
    // Read back: only when everything the others have is on it is any deleted.
    let left = missing(&have, &sources, country, false);
    if !left.is_empty() {
        let full = [have.emails.len() + left.emails.len(), have.phones.len() + left.phones.len(), have.addresses.len() + left.addresses.len()].iter().any(|n| *n > MAX_ENTRIES);
        r.parts[into_n].error = if full { "too_many" } else { "not_kept" }.into();
        return Ok(());
    }
    for m in active {
        let n = at(r, &m);
        let (mid, target, prev, snap) = (m.clone(), into.clone(), r.parts[n].card.clone(), r.target.clone());
        let (card, snap) = db::pool::with_user_db(pool, user, move |c| hand_over(c, &mid, &target, prev, snap, google_into)).await?;
        r.target = snap;
        r.parts[n].card = card;
        if !carry_over(books, pool, user, id, r, n, &into).await? {
            continue;
        }
        // Kept before the delete: an undo can put it back whatever happens
        // next, also a delete made whose answer was lost.
        r.parts[n].state = "deleting".into();
        save(pool, user, id, r).await?;
        match delete_as_read(books, pool, user, &m).await {
            Ok(()) => r.parts[n].state = "deleted".into(),
            Err(e) => r.parts[n].error = code(&e),
        }
        save(pool, user, id, r).await?;
    }
    Ok(())
}

/// Before contact `r.parts[n]` is deleted: what Rave does not read of its
/// card carried to `into` (and a Google person kept whole). The plan is
/// saved before anything is written, so an undo takes out all of it also
/// when the write stopped half-way; a try again writes only what is
/// missing. `false`: it could not be (the part's error says why; not deleted).
async fn carry_over(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record, n: usize, into: &str) -> Result<bool, String> {
    if r.parts[n].carried.is_none() {
        match books.plan_carry(user, &r.parts[n].id, into).await {
            Ok((carried, person)) => {
                r.parts[n].carried = Some(carried);
                if let Some(k) = &mut r.parts[n].card {
                    k.person = person;
                }
                save(pool, user, id, r).await?;
            }
            Err(e) => {
                r.parts[n].error = code(&e);
                save(pool, user, id, r).await?;
                return Ok(false);
            }
        }
    }
    let plan = r.parts[n].carried.clone().unwrap_or_default();
    if let Err(e) = books.apply_carry(user, into, &plan).await {
        r.parts[n].error = code(&e);
        save(pool, user, id, r).await?;
        return Ok(false);
    }
    Ok(true)
}

/// Before an undo changes anything at a server: the record marked as
/// undoing (its row and cards kept until the undo finishes).
async fn mark_undoing(pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record) -> Result<(), String> {
    if r.undoing {
        return Ok(());
    }
    r.undoing = true;
    save(pool, user, id, r).await
}

/// Undo: what was carried to `into` from the contacts deleted taken out of
/// it again. `false`: it could not be (the part's error says why).
async fn drop_carried(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record, into: &str) -> Result<bool, String> {
    for n in 0..r.parts.len() {
        let Some(c) = r.parts[n].carried.clone().filter(|c| !c.is_empty()) else { continue };
        mark_undoing(pool, user, id, r).await?;
        if let Err(e) = books.drop_carried(user, into, &c).await {
            r.parts[n].error = code(&e);
            save(pool, user, id, r).await?;
            return Ok(false);
        }
        r.parts[n].carried = Some(Carried::default());
        save(pool, user, id, r).await?;
    }
    Ok(true)
}

/// The state of a contact to delete found gone at its server: `deleted`
/// once its card was kept for a delete (a DELETE made whose answer was lost,
/// or a stop before it was saved: an undo puts it back), else `gone`
/// (deleted there by someone else; nothing to put back).
fn absent(p: &Part) -> &'static str {
    if p.card.is_some() { "deleted" } else { "gone" }
}

/// The card of contact `id` as stored: its etag and vCard.
fn stored_card(conn: &Connection, id: &str) -> Result<Option<(Option<String>, String)>, String> {
    conn.query_row(
        "SELECT o.etag, o.raw FROM contacts c JOIN card_objects o ON o.book_id = c.book_id AND o.href = c.card_href WHERE c.id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(sql)
}

/// Delete contact `id` from its book only as its card is stored (read
/// from its server just before): a newer copy there is not deleted
/// ([`EditError::Conflict`], never tried again with the newer etag).
async fn delete_as_read(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: &str) -> Result<(), EditError> {
    let cid = id.to_string();
    let (etag, raw) = db::pool::with_user_db(pool, user, move |c| stored_card(c, &cid)).await.map_err(EditError::Internal)?.ok_or(EditError::NotFound)?;
    books.delete_exact(user, id, etag.as_deref(), &raw).await
}

fn strings(conn: &Connection, sql_text: &str, id: &str) -> Result<Vec<String>, String> {
    let mut st = conn.prepare(sql_text).map_err(sql)?;
    st.query_map([id], |r| r.get(0)).map_err(sql)?.collect::<Result<_, _>>().map_err(sql)
}

/// Before contact `from` is deleted from its book: its card kept, and what
/// it has in Rave (chat links, groups, star, counts) given to `into`
/// (`prev`: kept by an earlier try, whose Rave side is kept).
fn hand_over(conn: &Connection, from: &str, into: &str, prev: Option<KeptCard>, mut snap: TargetSnap, google_into: bool) -> Result<(Option<KeptCard>, TargetSnap), String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let Some(c) = db::contacts::get_contact(&tx, from)? else { return Ok((prev, snap)) };
    let Some(place) = card_place(&tx, from)? else { return Ok((prev, snap)) };
    let local_extra: Option<String> = tx.query_row("SELECT local_extra FROM contacts WHERE id = ?1", [from], |r| r.get(0)).map_err(sql)?;
    let links = strings(&tx, "SELECT user_id FROM chat_contact_links WHERE contact_id = ?1 ORDER BY user_id", from)?;
    let groups = strings(&tx, "SELECT group_id FROM contact_group_members WHERE contact_id = ?1 ORDER BY group_id", from)?;
    let mut card = prev.unwrap_or(KeptCard {
        groups: groups.clone(),
        favourite: c.is_favorite,
        count: c.contact_count,
        last_contacted: c.last_contacted.clone(),
        local_extra,
        ..KeptCard::default()
    });
    (card.href, card.path, card.raw, card.google) = (place.href.clone(), place.path.clone(), place.raw.clone(), matches!(place.owner, BookOwner::Google(_)));
    for l in &links {
        if !card.links.contains(l) {
            card.links.push(l.clone());
        }
    }
    tx.execute("UPDATE chat_contact_links SET contact_id = ?2 WHERE contact_id = ?1", params![from, into]).map_err(sql)?;
    let theirs = strings(&tx, "SELECT group_id FROM contact_group_members WHERE contact_id = ?1", into)?;
    for g in groups.iter().filter(|g| !theirs.contains(g)) {
        tx.execute("INSERT OR IGNORE INTO contact_group_members (group_id, contact_id) VALUES (?1, ?2)", params![g, into]).map_err(sql)?;
        if !snap.groups_added.contains(g) {
            snap.groups_added.push(g.clone());
        }
    }
    let target = db::contacts::get_contact(&tx, into)?.ok_or("The contact moved into is gone")?;
    // A Google contact's star is Google's (as in a merge).
    if c.is_favorite && !target.is_favorite && !google_into {
        tx.execute("UPDATE contacts SET is_favorite = 1 WHERE id = ?1", [into]).map_err(sql)?;
        snap.starred = true;
    }
    if snap.counts.is_none() {
        snap.counts = Some((target.contact_count, target.last_contacted.clone()));
    }
    let last = [target.last_contacted.clone(), c.last_contacted.clone()].into_iter().flatten().max();
    tx.execute("UPDATE contacts SET contact_count = MAX(contact_count, ?2), last_contacted = ?3 WHERE id = ?1", params![into, c.contact_count, last]).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok((Some(card), snap))
}

// ---------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------

/// Undo link `id` with its writes (see the module docs): what each card got
/// taken out, the deleted contacts put back, then unlinked. Gives the
/// contacts whose additions could not be taken out because their book is
/// read-only (or gone) now, by name.
pub async fn undo(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, now: i64) -> Result<(Undone, Vec<String>), UndoFail> {
    let _running = running(pool, user).ok_or(UndoFail::Busy)?;
    let checked = db::pool::with_user_db(pool, user, move |c| {
        if let Err(e) = people::check_undo(c, id, now) {
            return Ok(Err(e));
        }
        c.query_row("SELECT after FROM contact_merges WHERE id = ?1", [id], |r| r.get::<_, String>(0)).map(Ok).map_err(sql)
    })
    .await?;
    let after = checked.map_err(UndoFail::Undo)?;
    let Some(mut r) = record_of(&after) else {
        let done = db::pool::with_user_db(pool, user, move |c| Ok(people::undo_link(c, id, now))).await?;
        return done.map(|u| (u, Vec::new())).map_err(UndoFail::Undo);
    };
    let (_, country) = load(pool, user, Vec::new()).await?;
    let country = country.as_deref();
    let mut left = Vec::new();
    for p in r.parts.iter_mut() {
        p.error.clear();
    }

    // What was added, taken out (only what is still there).
    for n in 0..r.parts.len() {
        if r.parts[n].added.is_empty() {
            continue;
        }
        let pid = r.parts[n].id.clone();
        match books.reread(user, &pid).await {
            Ok(None) | Err(EditError::NotFound) => r.parts[n].added = Added::default(),
            Err(e) => r.parts[n].error = code(&e),
            Ok(Some(place)) if !place.can_write || !books.serves(place.owner) => {
                left.push(r.parts[n].name.clone());
                r.parts[n].added = Added::default();
            }
            Ok(Some(place)) => {
                let had = place.fields();
                let want = without(&had, &r.parts[n].added, country);
                if want != had {
                    // From here on the row and its cards are kept until this undo finishes.
                    mark_undoing(pool, user, id, &mut r).await?;
                    if let Err(e) = books.update(user, &pid, &want).await {
                        r.parts[n].error = code(&e);
                        save(pool, user, id, &r).await?;
                        continue;
                    }
                    match books.reread(user, &pid).await {
                        Ok(Some(now)) if !kept(&now.fields(), &r.parts[n].added, country).is_empty() => {
                            r.parts[n].error = "not_kept".into();
                            save(pool, user, id, &r).await?;
                            continue;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            r.parts[n].error = code(&e);
                            save(pool, user, id, &r).await?;
                            continue;
                        }
                    }
                }
                r.parts[n].added = Added::default();
            }
        }
        save(pool, user, id, &r).await?;
    }
    if r.parts.iter().any(|p| !p.error.is_empty()) {
        save(pool, user, id, &r).await?;
        return Err(UndoFail::Partial(report(id, &r)));
    }
    // The deleted contacts back in their books, with their ids; first what
    // they carried to the contact moved into taken out of it.
    let into = r.write_part().map(|p| p.id.clone()).unwrap_or_default();
    if !drop_carried(books, pool, user, id, &mut r, &into).await? {
        return Err(UndoFail::Partial(report(id, &r)));
    }
    for n in 0..r.parts.len() {
        if r.parts[n].role != "move" || r.parts[n].state == "restored" {
            continue;
        }
        bring_back(books, pool, user, id, &mut r, n, (&into, false)).await?;
    }
    if r.parts.iter().any(|p| !p.error.is_empty()) {
        return Err(UndoFail::Partial(report(id, &r)));
    }
    // The contact moved into as it was in Rave, then unlinked.
    let (target, snap) = (into, r.target.clone());
    let done = db::pool::with_user_db(pool, user, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        for g in &snap.groups_added {
            tx.execute("DELETE FROM contact_group_members WHERE group_id = ?1 AND contact_id = ?2", params![g, target]).map_err(sql)?;
        }
        if snap.starred {
            tx.execute("UPDATE contacts SET is_favorite = 0 WHERE id = ?1", [&target]).map_err(sql)?;
        }
        if let Some((count, last)) = &snap.counts {
            tx.execute("UPDATE contacts SET contact_count = ?2, last_contacted = ?3 WHERE id = ?1", params![target, count, last]).map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(people::undo_link(c, id, now))
    })
    .await?;
    let undone = done.map_err(UndoFail::Undo)?;
    tracing::info!(link = id, "Contact link with writes undone");
    Ok((undone, left))
}

/// Undo for contact `r.parts[n]` that a move or a merge was to delete from
/// its book (`into`: the contact it went to). Deleted (or its DELETE sent,
/// and not there now): put back in its book with its old id (`any_address`: a
/// Google person also when another contact has all its addresses, as a
/// merge inside one book needs). There still (a delete refused): its chat
/// people back to it. Never handed over: nothing to do. Its `error` says
/// why when it could not be done; `restored` otherwise.
async fn bring_back(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record, n: usize, (into, any_address): (&str, bool)) -> Result<(), String> {
    let pid = r.parts[n].id.clone();
    let Some(card) = r.parts[n].card.clone() else {
        if r.parts[n].state == "deleted" {
            r.parts[n].error = "invalid".into();
        } else {
            r.parts[n].state = "restored".into();
        }
        return save(pool, user, id, r).await;
    };
    let Some(book) = r.parts[n].book else {
        r.parts[n].error = "invalid".into();
        return save(pool, user, id, r).await;
    };
    let mut there = false;
    if r.parts[n].state != "deleted" {
        let cid = pid.clone();
        let known = db::pool::with_user_db(pool, user, move |c| db::contacts::get_contact(c, &cid)).await?.is_some();
        if known {
            match books.reread(user, &pid).await {
                Ok(Some(_)) => there = true,
                Ok(None) => {}
                Err(e) => {
                    r.parts[n].error = code(&e);
                    return save(pool, user, id, r).await;
                }
            }
        }
    }
    if there {
        let (p, target) = (pid.clone(), into.to_string());
        db::pool::with_user_db(pool, user, move |c| {
            for l in &card.links {
                c.execute("UPDATE chat_contact_links SET contact_id = ?3 WHERE user_id = ?1 AND contact_id = ?2", params![l, target, p]).map_err(sql)?;
            }
            Ok(())
        })
        .await?;
    } else {
        if card.raw.is_empty() {
            r.parts[n].error = "expired".into();
            return save(pool, user, id, r).await;
        }
        // A Google person made again carries a mark, saved first: a try
        // whose answer was lost is found on the next try, not made twice.
        let marker = format!("rave-{id}-{pid}");
        let mut found = None;
        if card.google && card.making == marker {
            match books.find_restored(user, book, &marker).await {
                Ok(f) => found = f,
                Err(e) => {
                    r.parts[n].error = code(&e);
                    return save(pool, user, id, r).await;
                }
            }
        }
        let href = match found {
            Some(h) => h,
            None => {
                mark_undoing(pool, user, id, r).await?;
                if card.google
                    && let Some(k) = &mut r.parts[n].card
                {
                    k.making = marker.clone();
                    save(pool, user, id, r).await?;
                }
                let back = Back { path: &card.path, raw: &card.raw, person: card.person.as_ref(), marker: if card.google { &marker } else { "" } };
                match books.restore(user, book, &back, any_address).await {
                    Ok(h) => h,
                    Err(e) => {
                        r.parts[n].error = code(&e);
                        return save(pool, user, id, r).await;
                    }
                }
            }
        };
        let (p, target, k) = (pid.clone(), into.to_string(), card.clone());
        db::pool::with_user_db(pool, user, move |c| put_back(c, book, &href, &p, &target, &k)).await?;
        if card.google && card.favourite
            && let Err(e) = books.star(user, &pid, true).await
        {
            tracing::warn!(error = ?e, "Contact put back at Google, its star not");
        }
    }
    r.parts[n].state = "restored".into();
    if let Some(k) = &mut r.parts[n].card {
        k.making.clear();
    }
    save(pool, user, id, r).await
}

/// A deleted contact put back in its book (`href`): the contact made from
/// it gets its old id `old` (a Google person comes back under a new
/// resource name, so with a new contact), and its groups, chat links, star,
/// counts and what it kept in Rave only, from `into` where the move gave them.
fn put_back(conn: &Connection, book: i64, href: &str, old: &str, into: &str, card: &KeptCard) -> Result<(), String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let Some(made) = address_books::contact_of_card(&tx, book, href)? else {
        tracing::warn!("A contact put back in its book got no contact in Rave");
        return tx.commit().map_err(sql);
    };
    if made.id != old {
        let taken: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM contacts WHERE id = ?1)", [old], |r| r.get(0)).map_err(sql)?;
        if taken {
            return Err("Another contact has the id of the contact to put back".into());
        }
        tx.execute("UPDATE contacts SET id = ?2 WHERE id = ?1", params![made.id, old]).map_err(sql)?;
        tx.execute("UPDATE contact_photos SET contact_id = ?2 WHERE contact_id = ?1", params![made.id, old]).map_err(sql)?;
    }
    for g in &card.groups {
        tx.execute("INSERT OR IGNORE INTO contact_group_members (group_id, contact_id) SELECT id, ?2 FROM contact_groups WHERE id = ?1", params![g, old]).map_err(sql)?;
    }
    for l in &card.links {
        tx.execute("UPDATE chat_contact_links SET contact_id = ?3 WHERE user_id = ?1 AND contact_id = ?2", params![l, into, old]).map_err(sql)?;
    }
    if !card.google {
        tx.execute("UPDATE contacts SET is_favorite = ?2 WHERE id = ?1", params![old, card.favourite]).map_err(sql)?;
    }
    tx.execute("UPDATE contacts SET contact_count = ?2, last_contacted = ?3 WHERE id = ?1", params![old, card.count, card.last_contacted]).map_err(sql)?;
    if card.local_extra.is_some() {
        let extra = LocalExtra::from_column(card.local_extra.as_deref());
        address_books::set_local_extra(&tx, old, extra.as_ref())?;
    }
    tx.commit().map_err(sql)
}

pub mod in_book;

#[cfg(test)]
#[path = "book_merge_tests.rs"]
mod tests;
