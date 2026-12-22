use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A known address extracted from message headers (not necessarily a contact).
#[derive(Debug, Clone, Serialize)]
pub struct KnownAddress {
    pub email: String,
    pub name: String,
}

/// A contact record, mirroring the `contacts` table.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Contact {
    pub id: String,
    pub email: String,
    pub name: String,
    pub company: String,
    pub notes: String,
    pub is_favorite: bool,
    pub last_contacted: Option<String>,
    pub contact_count: i64,
    pub source: String,
    pub created_at: String,
    pub updated_at: String,
    /// The CardDAV address book (`card_books`) the contact comes from; `None`: Rave's own.
    pub book_id: Option<i64>,
    /// Its vCard in that book (`card_objects.href`); not sent to the browser.
    #[serde(skip)]
    pub card_href: Option<String>,
    /// What kind of address `email` is.
    pub email_kind: Kind,
    /// Phone numbers, as written, with their kinds.
    pub phones: Vec<Entry>,
    /// Addresses after the first (`email`).
    pub emails: Vec<Entry>,
    /// The version of its photo (`GET /api/contacts/{id}/photo?v=`), from its
    /// vCard; empty: none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub photo: String,
    /// `YYYY-MM-DD`, `--MM-DD` without the year, or empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub birthday: String,
    /// Postal addresses, with their kinds.
    pub addresses: Vec<PostalAddress>,
    /// Of an address-book contact: the entries of the above kept in Rave
    /// only (brought by contacts of Rave's own merged into it), never
    /// written to its card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_extra: Option<LocalExtra>,
    /// The person it is linked into with contacts of other address books
    /// (`contacts::people`), as the list and the card show it; set by the
    /// routes that send contacts to the browser, never stored here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonRef>,
}

/// A contact's person (contacts of different address books shown as one,
/// V159): its id, and whether this contact is the one whose name and photo
/// the person shows (listed for the person; the others are shown on its card).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PersonRef {
    pub id: String,
    pub primary: bool,
}

/// What contacts of Rave's own merged into an address-book contact brought
/// (Contacts → Duplicates): addresses, phone numbers and postal addresses
/// kept in Rave only, shown after the card's own each time the card is read
/// and never written to its server (`contacts.local_extra`, V157).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalExtra {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<PostalAddress>,
}

fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

/// The same phone number as written apart from spaces and punctuation.
fn same_number(a: &str, b: &str) -> bool {
    let (x, y) = (digits(a), digits(b));
    if x.is_empty() || y.is_empty() { a.trim() == b.trim() } else { x == y && a.trim().starts_with('+') == b.trim().starts_with('+') }
}

impl LocalExtra {
    pub fn is_empty(&self) -> bool {
        self.emails.is_empty() && self.phones.is_empty() && self.addresses.is_empty()
    }

    pub fn has_email(&self, v: &str) -> bool {
        self.emails.iter().any(|e| e.value.eq_ignore_ascii_case(v))
    }

    pub fn has_phone(&self, v: &str) -> bool {
        self.phones.iter().any(|e| same_number(&e.value, v))
    }

    pub fn has_address(&self, a: &PostalAddress) -> bool {
        self.addresses.contains(a)
    }

    /// These entries after `emails`, `phones` and `addresses`, each that is
    /// not there yet.
    pub fn add(&self, emails: &mut Vec<Entry>, phones: &mut Vec<Entry>, addresses: &mut Vec<PostalAddress>) {
        for e in &self.emails {
            if !emails.iter().any(|x| x.value.eq_ignore_ascii_case(&e.value)) {
                emails.push(e.clone());
            }
        }
        for p in &self.phones {
            if !phones.iter().any(|x| same_number(&x.value, &p.value)) {
                phones.push(p.clone());
            }
        }
        for a in &self.addresses {
            if !addresses.contains(a) {
                addresses.push(a.clone());
            }
        }
    }

    /// [`Self::add`] to a contact (its main address counts as one it has).
    pub fn add_to(&self, c: &mut Contact) {
        let mut emails: Vec<Entry> = std::iter::once(Entry { value: c.email.clone(), kind: c.email_kind.clone() }).chain(c.emails.drain(..)).collect();
        self.add(&mut emails, &mut c.phones, &mut c.addresses);
        c.emails = emails.into_iter().skip(1).collect();
    }

    /// `emails`, `phones` and `addresses` without these entries.
    pub fn strip(&self, emails: &mut Vec<Entry>, phones: &mut Vec<Entry>, addresses: &mut Vec<PostalAddress>) {
        emails.retain(|e| !self.has_email(&e.value));
        phones.retain(|p| !self.has_phone(&p.value));
        addresses.retain(|a| !self.has_address(a));
    }

    /// Those of these entries that are in `emails`, `phones` and
    /// `addresses` (what an edit kept of them), with the kinds written there.
    pub fn kept_in(&self, emails: &[Entry], phones: &[Entry], addresses: &[PostalAddress]) -> LocalExtra {
        LocalExtra {
            emails: emails.iter().filter(|e| self.has_email(&e.value)).cloned().collect(),
            phones: phones.iter().filter(|p| self.has_phone(&p.value)).cloned().collect(),
            addresses: addresses.iter().filter(|a| self.has_address(a)).cloned().collect(),
        }
    }

    /// As stored: `None` when empty.
    pub fn to_column(&self) -> Option<String> {
        (!self.is_empty()).then(|| serde_json::to_string(self).unwrap_or_default())
    }

    pub fn from_column(s: Option<&str>) -> Option<LocalExtra> {
        s.and_then(|s| serde_json::from_str::<LocalExtra>(s).ok()).filter(|x| !x.is_empty())
    }
}

/// A postal address (vCard `ADR`; its post-office box and extended address
/// are lines of `street`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PostalAddress {
    #[serde(default)]
    pub street: String,
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub postal_code: String,
    #[serde(default)]
    pub country: String,
    #[serde(flatten)]
    pub kind: Kind,
}

impl PostalAddress {
    /// Trimmed (lines of the street too, empty ones dropped), the kind cleaned.
    pub fn cleaned(self) -> Self {
        let t = |s: String| s.trim().to_string();
        let street = self.street.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
        PostalAddress { street, city: t(self.city), region: t(self.region), postal_code: t(self.postal_code), country: t(self.country), kind: self.kind.cleaned() }
    }

    pub fn is_empty(&self) -> bool {
        self.street.is_empty() && self.city.is_empty() && self.region.is_empty() && self.postal_code.is_empty() && self.country.is_empty()
    }
}

/// The kinds Rave knows of phone numbers and addresses (vCard `TYPE`s), in
/// the order they are kept.
pub const KINDS: [&str; 6] = ["home", "work", "cell", "main", "fax", "pager"];
const MAX_LABEL_CHARS: usize = 60;

/// What kind of phone number or address an entry is: the [`KINDS`] it has
/// and a label of the user's own (Apple's `X-ABLABEL`), shown instead.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Kind {
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

impl Kind {
    #[cfg(test)]
    pub fn of(types: &[&str]) -> Self {
        Kind { types: types.iter().map(|t| t.to_string()).collect(), label: String::new() }.cleaned()
    }

    /// Known types only, lower-case, each once, in [`KINDS`] order; the label trimmed.
    pub fn cleaned(self) -> Self {
        let have: Vec<String> = self.types.iter().map(|t| t.trim().to_ascii_lowercase()).collect();
        let types = KINDS.iter().filter(|k| have.iter().any(|t| t == *k)).map(|k| k.to_string()).collect();
        let label: String = self.label.trim().chars().filter(|c| !c.is_control()).take(MAX_LABEL_CHARS).collect();
        Kind { types, label }
    }
}

/// A phone number or address and its kind. Read also from a plain string
/// (contacts stored before kinds, older clients).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "EntryIn")]
pub struct Entry {
    pub value: String,
    #[serde(flatten)]
    pub kind: Kind,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EntryIn {
    Plain(String),
    Full {
        value: String,
        #[serde(default)]
        types: Vec<String>,
        #[serde(default)]
        label: String,
    },
}

impl From<EntryIn> for Entry {
    fn from(e: EntryIn) -> Self {
        match e {
            EntryIn::Plain(value) => Entry { value, kind: Kind::default() },
            EntryIn::Full { value, types, label } => Entry { value, kind: Kind { types, label }.cleaned() },
        }
    }
}

#[cfg(test)]
impl Entry {
    pub fn new(value: &str, types: &[&str]) -> Self {
        Entry { value: value.to_string(), kind: Kind::of(types) }
    }
}

impl From<&str> for Entry {
    fn from(value: &str) -> Self {
        Entry { value: value.to_string(), kind: Kind::default() }
    }
}

/// The values of entries.
#[cfg(test)]
pub fn values(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.value.as_str()).collect()
}

fn json_list(s: Option<String>) -> Vec<Entry> {
    s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn json_kind(s: Option<String>) -> Kind {
    s.and_then(|s| serde_json::from_str::<Kind>(&s).ok()).map(Kind::cleaned).unwrap_or_default()
}

/// Map a rusqlite row ([`CONTACT_SELECT_COLS`], in that order) to a Contact struct.
pub(crate) fn row_to_contact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Contact> {
    let is_favorite_int: i32 = row.get(5)?;
    Ok(Contact {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        company: row.get(3)?,
        notes: row.get(4)?,
        is_favorite: is_favorite_int != 0,
        last_contacted: row.get(6)?,
        contact_count: row.get(7)?,
        source: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        book_id: row.get(11)?,
        card_href: row.get(12)?,
        phones: json_list(row.get(13)?),
        emails: json_list(row.get(14)?),
        email_kind: json_kind(row.get(15)?),
        photo: row.get::<_, Option<String>>(16)?.unwrap_or_default(),
        birthday: row.get(17)?,
        addresses: row.get::<_, Option<String>>(18)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        local_extra: LocalExtra::from_column(row.get::<_, Option<String>>(19)?.as_deref()),
        person: None,
    })
}

/// The SELECT column list used by all queries that return `Contact`.
pub(crate) const CONTACT_SELECT_COLS: &str =
    "id, email, name, company, notes, is_favorite, last_contacted, contact_count, source, created_at, updated_at, book_id, card_href, phones, emails, email_kind, photo, birthday, addresses, local_extra";

/// Escape `%` and `_` in a search term to prevent LIKE wildcard injection.
fn escape_like(term: &str) -> String {
    term.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Insert or update a contact. All fields are written; the row is updated in
/// place, so columns not in `Contact` (card_read, local_fields) keep their
/// values. Never removes another contact: when another one has this very
/// address, it fails (the unique address). A contact without an address
/// has `email` empty (any number of them). Atomic, in a transaction or not
/// (a savepoint of its own).
pub fn upsert_contact(conn: &Connection, contact: &Contact) -> Result<(), String> {
    upsert_in_savepoint(conn, contact, false)
}

/// Another contact than `id` whose main address is exactly `email`: whether
/// it is in an address book. `None` when there is none (or `email` is empty).
pub fn address_holder(conn: &Connection, email: &str, id: &str) -> Result<Option<bool>, String> {
    if email.is_empty() {
        return Ok(None);
    }
    conn.query_row("SELECT book_id IS NOT NULL FROM contacts WHERE email = ?1 AND id <> ?2 LIMIT 1", params![email, id], |r| r.get::<_, bool>(0))
        .optional()
        .map_err(|e| format!("Failed to read contacts: {e}"))
}

/// [`upsert_contact`] for the contact form (and older clients that relied on
/// INSERT OR REPLACE): another contact with this very address gives way.
/// Only for a change the user made; syncs never remove contacts this way.
pub fn upsert_contact_replacing(conn: &Connection, contact: &Contact) -> Result<(), String> {
    upsert_in_savepoint(conn, contact, true)
}

fn upsert_in_savepoint(conn: &Connection, contact: &Contact, replace: bool) -> Result<(), String> {
    conn.execute_batch("SAVEPOINT upsert_contact").map_err(|e| format!("Failed to upsert contact: {e}"))?;
    let r = upsert_contact_rows(conn, contact, replace);
    let end = if r.is_ok() { "RELEASE upsert_contact" } else { "ROLLBACK TO upsert_contact; RELEASE upsert_contact" };
    conn.execute_batch(end).map_err(|e| format!("Failed to upsert contact: {e}"))?;
    r
}

fn upsert_contact_rows(conn: &Connection, contact: &Contact, replace: bool) -> Result<(), String> {
    if replace {
        // Only another contact with this very address: contacts without one
        // never give way to each other, nor one of an address book (the
        // insert then fails on the unique address).
        conn.execute("DELETE FROM contacts WHERE email = ?2 AND email <> '' AND id <> ?1 AND book_id IS NULL", params![contact.id, contact.email])
            .map_err(|e| format!("Failed to upsert contact: {e}"))?;
    }
    conn.execute(
        "INSERT INTO contacts
            (id, email, name, company, notes, is_favorite, last_contacted,
             contact_count, source, created_at, updated_at, book_id, card_href, phones, emails, email_kind, photo, birthday, addresses)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
         ON CONFLICT(id) DO UPDATE SET email = excluded.email, name = excluded.name, company = excluded.company,
            notes = excluded.notes, is_favorite = excluded.is_favorite, last_contacted = excluded.last_contacted,
            contact_count = excluded.contact_count, source = excluded.source, created_at = excluded.created_at,
            updated_at = excluded.updated_at, book_id = excluded.book_id, card_href = excluded.card_href,
            phones = excluded.phones, emails = excluded.emails, email_kind = excluded.email_kind, photo = excluded.photo,
            birthday = excluded.birthday, addresses = excluded.addresses",
        params![
            contact.id,
            contact.email,
            contact.name,
            contact.company,
            contact.notes,
            contact.is_favorite as i32,
            contact.last_contacted,
            contact.contact_count,
            contact.source,
            contact.created_at,
            contact.updated_at,
            contact.book_id,
            contact.card_href,
            serde_json::to_string(&contact.phones).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&contact.emails).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&contact.email_kind).unwrap_or_else(|_| "{}".into()),
            contact.photo,
            contact.birthday,
            serde_json::to_string(&contact.addresses).unwrap_or_else(|_| "[]".into()),
        ],
    )
    .map_err(|e| format!("Failed to upsert contact: {e}"))?;
    Ok(())
}

/// Every address of a contact with a photo (lower-case; the first address
/// first), with the contact's id and photo version: senders' photos.
pub fn photos_by_address(conn: &Connection) -> Result<Vec<(String, String, String)>, String> {
    let mut stmt = conn
        .prepare("SELECT id, email, emails, photo FROM contacts WHERE photo IS NOT NULL AND photo != ''")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, json_list(r.get(2)?), r.get::<_, String>(3)?)))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, email, more, photo) = row.map_err(|e| e.to_string())?;
        for address in std::iter::once(email).chain(more.into_iter().map(|e| e.value)) {
            // A contact without an address (only a phone) has no sender photo.
            if address.trim().is_empty() {
                continue;
            }
            out.push((address.trim().to_lowercase(), id.clone(), photo.clone()));
        }
    }
    Ok(out)
}

/// Get a contact by its primary key `id`. Returns `None` if not found.
pub fn get_contact(conn: &Connection, id: &str) -> Result<Option<Contact>, String> {
    let sql = format!("SELECT {CONTACT_SELECT_COLS} FROM contacts WHERE id = ?1");
    let result = conn.query_row(&sql, params![id], row_to_contact);

    match result {
        Ok(c) => Ok(Some(c)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("Failed to get contact: {e}")),
    }
}

/// Get a contact by email address. Returns `None` if not found, and for an
/// empty address (contacts without one are not found by it).
pub fn get_contact_by_email(conn: &Connection, email: &str) -> Result<Option<Contact>, String> {
    if email.trim().is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {CONTACT_SELECT_COLS} FROM contacts WHERE email = ?1");
    let result = conn.query_row(&sql, params![email], row_to_contact);

    match result {
        Ok(c) => Ok(Some(c)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("Failed to get contact by email: {e}")),
    }
}

/// What the contacts list's search matches: the name, the address, the
/// company and the phone numbers (a contact without an address is found by
/// its name, company or phone).
const LIST_SEARCH: &str = "name LIKE ?1 ESCAPE '\\' OR email LIKE ?1 ESCAPE '\\' OR company LIKE ?1 ESCAPE '\\' OR phones LIKE ?1 ESCAPE '\\'";

/// List contacts with optional search filter on name, address, company and phones.
/// Results are ordered by name ascending, with LIMIT/OFFSET pagination.
pub fn list_contacts(
    conn: &Connection,
    search: Option<&str>,
    limit: u32,
    offset: u32,
) -> Result<Vec<Contact>, String> {
    let (sql, has_search) = match search {
        Some(q) if !q.is_empty() => {
            let escaped = escape_like(q);
            let pattern = format!("%{escaped}%");
            let sql = format!(
                "SELECT {CONTACT_SELECT_COLS} FROM contacts
                 WHERE {LIST_SEARCH}
                 ORDER BY name ASC
                 LIMIT ?2 OFFSET ?3"
            );
            // We need to pass the pattern, so we store it and handle below.
            // To keep things simple we branch on has_search.
            drop(pattern);
            (sql, Some(escaped))
        }
        _ => {
            let sql = format!(
                "SELECT {CONTACT_SELECT_COLS} FROM contacts
                 ORDER BY name ASC
                 LIMIT ?1 OFFSET ?2"
            );
            (sql, None)
        }
    };

    match has_search {
        Some(escaped) => {
            let pattern = format!("%{escaped}%");
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| format!("Failed to prepare list_contacts: {e}"))?;
            let rows = stmt
                .query_map(params![pattern, limit, offset], row_to_contact)
                .map_err(|e| format!("Failed to query contacts: {e}"))?;
            let mut contacts = Vec::new();
            for row in rows {
                contacts.push(row.map_err(|e| format!("Failed to read contact row: {e}"))?);
            }
            Ok(contacts)
        }
        None => {
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| format!("Failed to prepare list_contacts: {e}"))?;
            let rows = stmt
                .query_map(params![limit, offset], row_to_contact)
                .map_err(|e| format!("Failed to query contacts: {e}"))?;
            let mut contacts = Vec::new();
            for row in rows {
                contacts.push(row.map_err(|e| format!("Failed to read contact row: {e}"))?);
            }
            Ok(contacts)
        }
    }
}

/// Count contacts with optional search filter (same WHERE clause as list_contacts).
pub fn count_contacts(conn: &Connection, search: Option<&str>) -> Result<usize, String> {
    match search {
        Some(q) if !q.is_empty() => {
            let escaped = escape_like(q);
            let pattern = format!("%{escaped}%");
            conn.query_row(
                &format!("SELECT COUNT(*) FROM contacts WHERE {LIST_SEARCH}"),
                params![pattern],
                |row| row.get::<_, usize>(0),
            )
            .map_err(|e| format!("Failed to count contacts: {e}"))
        }
        _ => conn
            .query_row("SELECT COUNT(*) FROM contacts", [], |row| {
                row.get::<_, usize>(0)
            })
            .map_err(|e| format!("Failed to count contacts: {e}")),
    }
}

/// Delete a contact by id. Returns `true` if a row was deleted.
pub fn delete_contact(conn: &Connection, id: &str) -> Result<bool, String> {
    let deleted = conn
        .execute("DELETE FROM contacts WHERE id = ?1", params![id])
        .map_err(|e| format!("Failed to delete contact: {e}"))?;
    if deleted > 0 {
        // People in chats linked to it show their network names again.
        crate::db::chat_links::remove_contact(conn, id)?;
    }
    Ok(deleted > 0)
}

/// Search contacts by name or email using LIKE with escaped wildcards, for
/// suggesting recipients: only contacts with an address.
/// Results are ordered by name ascending.
pub fn search_contacts(conn: &Connection, query: &str, limit: u32) -> Result<Vec<Contact>, String> {
    let escaped = escape_like(query);
    let pattern = format!("%{escaped}%");

    let sql = format!(
        "SELECT {CONTACT_SELECT_COLS} FROM contacts
         WHERE email <> '' AND (name LIKE ?1 ESCAPE '\\' OR email LIKE ?1 ESCAPE '\\')
         ORDER BY name ASC
         LIMIT ?2"
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Failed to prepare search_contacts: {e}"))?;
    let rows = stmt
        .query_map(params![pattern, limit], row_to_contact)
        .map_err(|e| format!("Failed to query search contacts: {e}"))?;

    let mut contacts = Vec::new();
    for row in rows {
        contacts.push(row.map_err(|e| format!("Failed to read contact row: {e}"))?);
    }
    Ok(contacts)
}

/// The digits of a query typed as a phone number; `None` when the text is
/// not phone-like (anything but digits, `+`, spaces, `-`, `.`, `/` and
/// brackets) or has fewer than three digits.
pub fn phone_query_digits(query: &str) -> Option<String> {
    let q = query.trim();
    if !q.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '.' | '/' | '(' | ')')) {
        return None;
    }
    let digits: String = q.chars().filter(char::is_ascii_digit).collect();
    (digits.len() >= 3).then_some(digits)
}

/// Whether a phone number holds the digits of a query, however either is
/// written: "070-483" matches "+46 70 483 12 34" (a leading trunk `0` or
/// international `00` of the query may stand for a country code).
pub fn phone_matches(phone: &str, query_digits: &str) -> bool {
    let p: String = phone.chars().filter(char::is_ascii_digit).collect();
    if p.contains(query_digits) {
        return true;
    }
    let national = query_digits.strip_prefix("00").or_else(|| query_digits.strip_prefix('0'));
    national.is_some_and(|n| n.len() >= 2 && p.contains(n))
}

/// The name and phone numbers of every named contact with a phone number
/// (chat: names for people the networks only know by number).
#[cfg_attr(not(feature = "matrix"), allow(dead_code))]
pub fn names_with_phones(conn: &Connection) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut stmt = conn
        .prepare("SELECT name, phones FROM contacts WHERE name <> '' AND phones IS NOT NULL AND phones <> '[]' ORDER BY name COLLATE NOCASE, id")
        .map_err(|e| format!("Failed to prepare names_with_phones: {e}"))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, json_list(r.get(1)?))))
        .map_err(|e| format!("Failed to query contacts: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        let (name, phones) = row.map_err(|e| format!("Failed to read contact row: {e}"))?;
        out.push((name, phones.into_iter().map(|p| p.value).collect()));
    }
    Ok(out)
}

/// Contacts matching a search by an AI agent (`search_contacts`): the
/// name, any email address, the company, a postal address or a phone
/// number (as written, or by its digits when the query looks like one).
/// Contacts without an email address are included. By name, at most `limit`.
pub fn find_contacts(conn: &Connection, query: &str, limit: u32) -> Result<Vec<Contact>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = format!("%{}%", escape_like(q));
    let sql = format!(
        "SELECT {CONTACT_SELECT_COLS} FROM contacts
         WHERE {LIST_SEARCH} OR emails LIKE ?1 ESCAPE '\\' OR addresses LIKE ?1 ESCAPE '\\'
         ORDER BY name COLLATE NOCASE ASC, id
         LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| format!("Failed to prepare find_contacts: {e}"))?;
    let mut found: Vec<Contact> = stmt
        .query_map(params![pattern, limit], row_to_contact)
        .map_err(|e| format!("Failed to query contacts: {e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("Failed to read contact row: {e}"))?;
    if let Some(digits) = phone_query_digits(q) {
        // Only the names and phones of every contact are read; the hits that
        // make the limit in full after.
        let mut stmt = conn
            .prepare("SELECT id, name, phones FROM contacts WHERE phones IS NOT NULL AND phones <> '[]'")
            .map_err(|e| format!("Failed to prepare find_contacts: {e}"))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, json_list(r.get(2)?))))
            .map_err(|e| format!("Failed to query contacts: {e}"))?;
        // (lower-case name, id, the contact when already read)
        let mut all: Vec<(String, String, Option<Contact>)> = found.drain(..).map(|c| (c.name.to_lowercase(), c.id.clone(), Some(c))).collect();
        for row in rows {
            let (id, name, phones) = row.map_err(|e| format!("Failed to read contact row: {e}"))?;
            if !all.iter().any(|(_, f, _)| *f == id) && phones.iter().any(|p| phone_matches(&p.value, &digits)) {
                all.push((name.to_lowercase(), id, None));
            }
        }
        all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        all.truncate(limit as usize);
        for (_, id, have) in all {
            match have {
                Some(c) => found.push(c),
                None => found.extend(get_contact(conn, &id)?),
            }
        }
    }
    Ok(found)
}

/// Search known addresses from the denormalized `known_addresses` table.
/// Excludes any addresses already present in the contacts table.
/// Returns distinct addresses ordered by email ascending.
pub fn search_known_addresses(
    conn: &Connection,
    query: &str,
    limit: u32,
) -> Result<Vec<KnownAddress>, String> {
    let escaped = escape_like(query);
    let pattern = format!("%{escaped}%");

    let sql = r#"
        SELECT email, name
        FROM known_addresses
        WHERE (email LIKE ?1 ESCAPE '\' OR name LIKE ?1 ESCAPE '\')
          AND email NOT IN (SELECT email FROM contacts)
        ORDER BY email ASC
        LIMIT ?2
    "#;

    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("Failed to prepare search_known_addresses: {e}"))?;

    let rows = stmt
        .query_map(params![pattern, limit], |row| {
            Ok(KnownAddress {
                email: row.get(0)?,
                name: row.get(1)?,
            })
        })
        .map_err(|e| format!("Failed to query known addresses: {e}"))?;

    let mut addresses = Vec::new();
    for row in rows {
        addresses.push(row.map_err(|e| format!("Failed to read known address row: {e}"))?);
    }
    Ok(addresses)
}

/// Whether an address from a message header is a real address worth suggesting:
/// one `@`, a dotted domain, no spaces or quotes, and not one of the stand-ins
/// IMAP servers put in for headers they could not parse (`MISSING_DOMAIN`,
/// `SYNTAX_ERROR`, undecoded `=?charset?…?=` words).
pub fn is_plausible_address(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else { return false };
    !local.is_empty()
        && email.len() <= 254
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !email.chars().any(|c| c.is_whitespace() || matches!(c, '"' | '<' | '>' | ',' | ';'))
        && !email.contains("=?")
        && !domain.eq_ignore_ascii_case("MISSING_DOMAIN")
        && !domain.eq_ignore_ascii_case("SYNTAX_ERROR")
}

/// `(last_sent, last_received)` per lower-cased known address.
pub fn address_recency(conn: &Connection) -> Result<std::collections::HashMap<String, (i64, i64)>, String> {
    let mut stmt = conn
        .prepare("SELECT lower(email), MAX(last_sent), MAX(last_received) FROM known_addresses GROUP BY lower(email)")
        .map_err(|e| format!("Failed to prepare address_recency: {e}"))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))))
        .map_err(|e| format!("Failed to query address_recency: {e}"))?;
    Ok(rows.flatten().collect())
}

/// Which way a message went, for the recency of its addresses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MailDirection {
    /// In a sent folder: its recipients are people the user writes to.
    Sent,
    /// Received mail: its sender wrote to the user.
    Received,
    /// Junk or trash: the addresses are not remembered.
    Ignored,
}

/// Populate the `known_addresses` table from a single message's header fields,
/// and move `last_sent` (recipients of sent mail) or `last_received` (the
/// sender of received mail) forward to the message's date.
pub fn populate_known_addresses(
    conn: &Connection,
    from_address: &str,
    from_name: &str,
    to_json: &str,
    cc_json: &str,
    date_epoch: i64,
    direction: MailDirection,
) -> Result<(), String> {
    // Junk and trash teach nothing: spam senders must not become suggestions.
    if direction == MailDirection::Ignored {
        return Ok(());
    }
    if is_plausible_address(from_address) {
        let received = if direction == MailDirection::Received { date_epoch } else { 0 };
        conn.execute(
            "INSERT INTO known_addresses (email, name, last_received) VALUES (?1, ?2, ?3)
             ON CONFLICT(email) DO UPDATE SET
                 name = CASE WHEN excluded.name != '' THEN excluded.name ELSE name END,
                 last_received = MAX(last_received, excluded.last_received)",
            params![from_address, from_name, received],
        )
        .map_err(|e| format!("Failed to insert known address (from): {e}"))?;
    }

    let sent = if direction == MailDirection::Sent { date_epoch } else { 0 };
    insert_addresses_from_json(conn, to_json, sent)?;
    insert_addresses_from_json(conn, cc_json, sent)?;

    Ok(())
}

/// Parse a JSON array of `{"address": "...", "name": "..."}` objects and insert
/// each into `known_addresses`.
fn insert_addresses_from_json(conn: &Connection, json: &str, last_sent: i64) -> Result<(), String> {
    let entries: Vec<serde_json::Value> = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(_) => return Ok(()), // Invalid JSON, skip silently.
    };

    for entry in &entries {
        let email = entry
            .get("address")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !is_plausible_address(email) {
            continue;
        }
        let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("");
        conn.execute(
            "INSERT INTO known_addresses (email, name, last_sent) VALUES (?1, ?2, ?3)
             ON CONFLICT(email) DO UPDATE SET
                 name = CASE WHEN excluded.name != '' THEN excluded.name ELSE name END,
                 last_sent = MAX(last_sent, excluded.last_sent)",
            params![email, name, last_sent],
        )
        .map_err(|e| format!("Failed to insert known address (json): {e}"))?;
    }

    Ok(())
}

/// Increment the contact_count by 1 and set last_contacted to now for the
/// contact with the given email address.
#[allow(dead_code)]
pub fn increment_contact_count(conn: &Connection, email: &str) -> Result<(), String> {
    conn.execute(
        "UPDATE contacts
         SET contact_count = contact_count + 1,
             last_contacted = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
             updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
         WHERE email = ?1 AND email <> ''",
        params![email],
    )
    .map_err(|e| format!("Failed to increment contact count: {e}"))?;
    Ok(())
}

/// Auto-add a contact if one with the same email does not already exist.
/// Uses INSERT OR IGNORE so existing contacts are not overwritten.
/// Source is set to 'auto'.
#[allow(dead_code)]
pub fn auto_add_contact(conn: &Connection, email: &str, name: &str) -> Result<(), String> {
    if email.trim().is_empty() {
        return Ok(());
    }
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT OR IGNORE INTO contacts (id, email, name, source)
         VALUES (?1, ?2, ?3, 'auto')",
        params![id, email, name],
    )
    .map_err(|e| format!("Failed to auto-add contact: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::pool::open_test_db;

    /// Helper: create a sample Contact with sensible defaults.
    fn sample_contact(id: &str, email: &str, name: &str) -> Contact {
        Contact {
            id: id.to_string(),
            email: email.to_string(),
            name: name.to_string(),
            company: String::new(),
            notes: String::new(),
            is_favorite: false,
            last_contacted: None,
            contact_count: 0,
            source: "manual".to_string(),
            created_at: "2024-01-01 00:00:00".to_string(),
            updated_at: "2024-01-01 00:00:00".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn phone_numbers_match_by_their_digits() {
        assert_eq!(phone_query_digits("070-483").as_deref(), Some("070483"));
        assert_eq!(phone_query_digits("+46 (70) 483"), Some("4670483".into()));
        assert!(phone_query_digits("anna").is_none());
        assert!(phone_query_digits("12").is_none(), "too short");
        assert!(phone_matches("+46 70 483 12 34", "070483"), "the trunk 0 stands for the country code");
        assert!(phone_matches("+4670483123", "4670483"));
        assert!(phone_matches("070-483 12 34", "070483"));
        assert!(phone_matches("+46 70 483 12 34", "004670483"));
        assert!(!phone_matches("+46 8 555 12", "070483"));
    }

    #[test]
    fn names_with_phones_lists_named_contacts_with_numbers() {
        let conn = open_test_db();
        let mut a = sample_contact("a", "anna@example.com", "Anna");
        a.phones = vec![Entry::new("+46 70 000 00 01", &["cell"])];
        upsert_contact(&conn, &a).unwrap();
        upsert_contact(&conn, &sample_contact("b", "bob@example.com", "Bob")).unwrap();
        let mut nameless = sample_contact("c", "c@example.com", "");
        nameless.phones = vec![Entry::new("070-000 00 02", &[])];
        upsert_contact(&conn, &nameless).unwrap();
        assert_eq!(names_with_phones(&conn).unwrap(), vec![("Anna".to_string(), vec!["+46 70 000 00 01".to_string()])]);
    }

    #[test]
    fn find_contacts_reaches_postal_addresses_other_emails_and_phones() {
        let conn = open_test_db();
        let mut a = sample_contact("a", "", "Anna Phone");
        a.phones = vec![Entry::new("+46 70 483 12 34", &["cell"])];
        a.addresses = vec![PostalAddress { street: "Storgatan 1".into(), city: "Lund".into(), ..Default::default() }];
        upsert_contact(&conn, &a).unwrap();
        let mut b = sample_contact("b", "bob@example.com", "Bob");
        b.emails = vec![Entry::new("bob@work.example", &["work"])];
        b.company = "Acme".into();
        upsert_contact(&conn, &b).unwrap();
        let ids = |q: &str| find_contacts(&conn, q, 10).unwrap().into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids("070-483"), ["a"]);
        assert_eq!(ids("storgatan"), ["a"]);
        assert_eq!(ids("Lund"), ["a"]);
        assert_eq!(ids("work.example"), ["b"]);
        assert_eq!(ids("acme"), ["b"]);
        assert_eq!(ids("a"), ["a", "b"], "by name");
        assert!(ids("   ").is_empty());
    }

    #[test]
    fn an_upsert_keeps_the_columns_it_does_not_write_and_is_all_or_nothing() {
        let conn = open_test_db();
        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice")).unwrap();
        conn.execute("UPDATE contacts SET card_read = 3, local_fields = '{\"x\":1}' WHERE id = 'c1'", []).unwrap();
        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice A")).unwrap();
        let kept: (i64, String, String) =
            conn.query_row("SELECT card_read, local_fields, name FROM contacts WHERE id = 'c1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(kept, (3, r#"{"x":1}"#.to_string(), "Alice A".to_string()));

        // Without replacing, another contact's very address is refused and
        // that contact stays.
        assert!(upsert_contact(&conn, &sample_contact("c2", "alice@example.com", "Other")).is_err());
        assert_eq!(get_contact_by_email(&conn, "alice@example.com").unwrap().unwrap().id, "c1");

        // The insert fails after the other contact with the address was
        // deleted: that one is back.
        conn.execute_batch("CREATE TEMP TRIGGER refuse BEFORE INSERT ON contacts WHEN NEW.id = 'c2' BEGIN SELECT RAISE(ABORT, 'refused'); END").unwrap();
        assert!(upsert_contact_replacing(&conn, &sample_contact("c2", "alice@example.com", "Other")).is_err());
        assert_eq!(get_contact_by_email(&conn, "alice@example.com").unwrap().unwrap().id, "c1");
        // In a transaction too, which goes on.
        conn.execute_batch("BEGIN").unwrap();
        assert!(upsert_contact_replacing(&conn, &sample_contact("c2", "alice@example.com", "Other")).is_err());
        upsert_contact(&conn, &sample_contact("c3", "bob@example.com", "Bob")).unwrap();
        conn.execute_batch("COMMIT").unwrap();
        assert_eq!(get_contact_by_email(&conn, "alice@example.com").unwrap().unwrap().id, "c1");
        assert!(get_contact(&conn, "c3").unwrap().is_some());
    }

    #[test]
    fn contacts_without_an_address_are_many_never_replaced_and_not_suggested() {
        let conn = open_test_db();
        let phone_only = |id: &str, name: &str, phone: &str| Contact { phones: vec![phone.into()], ..sample_contact(id, "", name) };
        upsert_contact(&conn, &phone_only("p1", "Plumber", "+46 8 555")).unwrap();
        upsert_contact(&conn, &phone_only("p2", "Painter", "+46 8 666")).unwrap();
        // The form's save of one never removes another without an address.
        upsert_contact_replacing(&conn, &phone_only("p3", "Plasterer", "+46 8 777")).unwrap();
        upsert_contact(&conn, &sample_contact("c1", "pia@example.com", "Pia")).unwrap();
        assert_eq!(count_contacts(&conn, None).unwrap(), 4);
        assert!(get_contact_by_email(&conn, "").unwrap().is_none());
        // Found in the list by name or phone; not suggested as a recipient.
        assert_eq!(list_contacts(&conn, Some("8 666"), 10, 0).unwrap().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["p2"]);
        assert_eq!(count_contacts(&conn, Some("P")).unwrap(), 4);
        assert_eq!(search_contacts(&conn, "P", 10).unwrap().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["c1"]);
        // No sender photo by an empty address.
        conn.execute("UPDATE contacts SET photo = 'v1'", []).unwrap();
        let photos = photos_by_address(&conn).unwrap();
        assert_eq!(photos.iter().map(|(a, ..)| a.as_str()).collect::<Vec<_>>(), ["pia@example.com"]);
        // Counting and auto-adding by an empty address do nothing.
        increment_contact_count(&conn, "").unwrap();
        auto_add_contact(&conn, "", "Nobody").unwrap();
        assert_eq!(count_contacts(&conn, None).unwrap(), 4);
        assert!(list_contacts(&conn, None, 10, 0).unwrap().iter().all(|c| c.contact_count == 0));
    }

    #[test]
    fn test_upsert_and_get_contact() {
        let conn = open_test_db();
        let contact = sample_contact("c1", "alice@example.com", "Alice");

        upsert_contact(&conn, &contact).unwrap();

        let fetched = get_contact(&conn, "c1").unwrap();
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.id, "c1");
        assert_eq!(fetched.email, "alice@example.com");
        assert_eq!(fetched.name, "Alice");
        assert_eq!(fetched.source, "manual");
    }

    #[test]
    fn test_get_contact_by_email() {
        let conn = open_test_db();
        let contact = sample_contact("c2", "bob@example.com", "Bob");
        upsert_contact(&conn, &contact).unwrap();

        let fetched = get_contact_by_email(&conn, "bob@example.com").unwrap();
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.id, "c2");
        assert_eq!(fetched.name, "Bob");

        // Non-existent email returns None.
        let missing = get_contact_by_email(&conn, "nobody@example.com").unwrap();
        assert!(missing.is_none());
    }

    #[test]
    fn test_list_contacts() {
        let conn = open_test_db();
        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice")).unwrap();
        upsert_contact(&conn, &sample_contact("c2", "bob@example.com", "Bob")).unwrap();

        let all = list_contacts(&conn, None, 100, 0).unwrap();
        assert_eq!(all.len(), 2);

        // Ordered by name ASC: Alice, Bob.
        assert_eq!(all[0].name, "Alice");
        assert_eq!(all[1].name, "Bob");
    }

    #[test]
    fn test_search_contacts() {
        let conn = open_test_db();
        upsert_contact(
            &conn,
            &sample_contact("c1", "alice@example.com", "Alice Smith"),
        )
        .unwrap();
        upsert_contact(&conn, &sample_contact("c2", "bob@example.com", "Bob Jones")).unwrap();

        // Search by name should find only Alice.
        let results = search_contacts(&conn, "Alice", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Alice Smith");

        // Search by email should find only Bob.
        let results = search_contacts(&conn, "bob@", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Bob Jones");
    }

    #[test]
    fn test_delete_contact() {
        let conn = open_test_db();
        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice")).unwrap();

        let deleted = delete_contact(&conn, "c1").unwrap();
        assert!(deleted);

        // Should be gone now.
        let fetched = get_contact(&conn, "c1").unwrap();
        assert!(fetched.is_none());

        // Deleting again returns false.
        let deleted_again = delete_contact(&conn, "c1").unwrap();
        assert!(!deleted_again);
    }

    #[test]
    fn test_auto_add_contact() {
        let conn = open_test_db();

        auto_add_contact(&conn, "auto@example.com", "Auto User").unwrap();

        let fetched = get_contact_by_email(&conn, "auto@example.com").unwrap();
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.source, "auto");
        assert_eq!(fetched.name, "Auto User");

        // Auto-adding the same email again should be a no-op (INSERT OR IGNORE).
        auto_add_contact(&conn, "auto@example.com", "Different Name").unwrap();
        let fetched2 = get_contact_by_email(&conn, "auto@example.com")
            .unwrap()
            .unwrap();
        assert_eq!(fetched2.name, "Auto User"); // Name should NOT change.
    }

    #[test]
    fn test_increment_contact_count() {
        let conn = open_test_db();
        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice")).unwrap();

        // Increment twice.
        increment_contact_count(&conn, "alice@example.com").unwrap();
        increment_contact_count(&conn, "alice@example.com").unwrap();

        let fetched = get_contact_by_email(&conn, "alice@example.com")
            .unwrap()
            .unwrap();
        assert_eq!(fetched.contact_count, 2);
        assert!(fetched.last_contacted.is_some());
    }

    #[test]
    fn test_search_known_addresses_basic() {
        let conn = open_test_db();

        // Populate known_addresses directly (simulating what happens at sync time).
        populate_known_addresses(&conn, "alice@test.com", "Alice From", "[]", "[]", 0, MailDirection::Received).unwrap();
        populate_known_addresses(
            &conn,
            "sender@other.com",
            "Sender",
            r#"[{"name":"Bob To","address":"bob@test.com"}]"#,
            "[]", 0, MailDirection::Received)
        .unwrap();
        populate_known_addresses(
            &conn,
            "sender@other.com",
            "Sender",
            "[]",
            r#"[{"name":"Charlie Cc","address":"charlie@test.com"}]"#, 0, MailDirection::Received)
        .unwrap();

        let results = search_known_addresses(&conn, "test.com", 10).unwrap();
        assert_eq!(results.len(), 3);

        assert_eq!(results[0].email, "alice@test.com");
        assert_eq!(results[0].name, "Alice From");
        assert_eq!(results[1].email, "bob@test.com");
        assert_eq!(results[1].name, "Bob To");
        assert_eq!(results[2].email, "charlie@test.com");
        assert_eq!(results[2].name, "Charlie Cc");
    }

    #[test]
    fn test_search_known_addresses_excludes_contacts() {
        let conn = open_test_db();

        // Add alice@test.com as a contact.
        upsert_contact(
            &conn,
            &sample_contact("c1", "alice@test.com", "Alice Contact"),
        )
        .unwrap();

        // Populate known_addresses (simulating sync).
        populate_known_addresses(&conn, "alice@test.com", "Alice From", "[]", "[]", 0, MailDirection::Received).unwrap();
        populate_known_addresses(
            &conn,
            "bob@test.com",
            "Bob From",
            r#"[{"name":"Alice To","address":"alice@test.com"}]"#,
            "[]", 0, MailDirection::Received)
        .unwrap();
        populate_known_addresses(
            &conn,
            "charlie@test.com",
            "Charlie",
            "[]",
            r#"[{"name":"Alice Cc","address":"alice@test.com"}]"#, 0, MailDirection::Received)
        .unwrap();

        // Search for "test.com" should exclude alice@test.com (she's a contact).
        let results = search_known_addresses(&conn, "test.com", 10).unwrap();

        // Should only have bob and charlie (alice excluded from all sources).
        assert_eq!(results.len(), 2);
        let emails: Vec<&str> = results.iter().map(|a| a.email.as_str()).collect();
        assert!(emails.contains(&"bob@test.com"));
        assert!(emails.contains(&"charlie@test.com"));
        assert!(!emails.contains(&"alice@test.com"));
    }

    #[test]
    fn test_search_known_addresses_handles_invalid_json() {
        let conn = open_test_db();

        // Populate known_addresses (simulating sync).
        populate_known_addresses(&conn, "valid@test.com", "Valid User", "[]", "[]", 0, MailDirection::Received).unwrap();
        populate_known_addresses(
            &conn,
            "sender@other.com",
            "Sender",
            r#"[{"name":"","address":"emptyname@test.com"}]"#,
            r#"[{"name":"Cc Person","address":"ccperson@test.com"}]"#, 0, MailDirection::Received)
        .unwrap();
        populate_known_addresses(
            &conn,
            "sender@other.com",
            "Sender",
            r#"[{"name":"Json Person","address":"json@test.com"}]"#,
            "[]", 0, MailDirection::Received)
        .unwrap();

        let results = search_known_addresses(&conn, "test.com", 10).unwrap();

        assert_eq!(results.len(), 4);
        let emails: Vec<&str> = results.iter().map(|a| a.email.as_str()).collect();
        assert!(emails.contains(&"valid@test.com"));
        assert!(emails.contains(&"emptyname@test.com"));
        assert!(emails.contains(&"ccperson@test.com"));
        assert!(emails.contains(&"json@test.com"));
    }

    #[test]
    fn test_populate_known_addresses_deduplicates() {
        let conn = open_test_db();

        populate_known_addresses(&conn, "alice@test.com", "Alice", "[]", "[]", 0, MailDirection::Received).unwrap();
        // Same email again with non-empty name -- should update the name.
        populate_known_addresses(&conn, "alice@test.com", "Alice Different", "[]", "[]", 0, MailDirection::Received).unwrap();

        let results = search_known_addresses(&conn, "alice@test.com", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Alice Different");
    }

    #[test]
    fn test_populate_known_addresses_skips_invalid_json() {
        let conn = open_test_db();

        // Invalid JSON in to_addresses should not cause an error.
        populate_known_addresses(&conn, "sender@test.com", "Sender", "not valid json", "[]", 0, MailDirection::Received)
            .unwrap();

        let results = search_known_addresses(&conn, "sender@test.com", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].email, "sender@test.com");
    }

    #[test]
    fn test_count_contacts_no_search() {
        let conn = open_test_db();
        assert_eq!(count_contacts(&conn, None).unwrap(), 0);

        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice")).unwrap();
        upsert_contact(&conn, &sample_contact("c2", "bob@example.com", "Bob")).unwrap();

        assert_eq!(count_contacts(&conn, None).unwrap(), 2);
    }

    #[test]
    fn test_count_contacts_with_search() {
        let conn = open_test_db();
        upsert_contact(&conn, &sample_contact("c1", "alice@example.com", "Alice Smith")).unwrap();
        upsert_contact(&conn, &sample_contact("c2", "bob@example.com", "Bob Jones")).unwrap();

        // Matches by name.
        assert_eq!(count_contacts(&conn, Some("Alice")).unwrap(), 1);
        // Matches by email domain.
        assert_eq!(count_contacts(&conn, Some("example.com")).unwrap(), 2);
        // No match.
        assert_eq!(count_contacts(&conn, Some("nobody")).unwrap(), 0);
    }

    #[test]
    fn recency_moves_forward_by_direction() {
        let conn = open_test_db();
        let to = r#"[{"address":"Bob@test.com","name":"Bob"}]"#;
        populate_known_addresses(&conn, "me@test.com", "Me", to, "[]", 100, MailDirection::Sent).unwrap();
        populate_known_addresses(&conn, "bob@test.com", "Bob", "[]", "[]", 200, MailDirection::Received).unwrap();
        populate_known_addresses(&conn, "me@test.com", "Me", to, "[]", 50, MailDirection::Sent).unwrap(); // older
        populate_known_addresses(&conn, "spam@test.com", "S", "[]", "[]", 300, MailDirection::Ignored).unwrap();
        let r = address_recency(&conn).unwrap();
        assert_eq!(r["bob@test.com"], (100, 200));
        assert_eq!(r["me@test.com"], (0, 0));
        assert!(!r.contains_key("spam@test.com"), "junk senders are not collected");
    }

    #[test]
    fn implausible_addresses_are_not_kept() {
        for bad in [
            "=?ISO-8859-1?Q?=22H=E5kan?=@MISSING_DOMAIN",
            "Loan@SYNTAX_ERROR",
            "Undisclosed recipients",
            "MAILER-DAEMON@localhost",
            "a@b@c.se",
            "",
        ] {
            assert!(!is_plausible_address(bad), "{bad}");
        }
        assert!(is_plausible_address("anna.berg+news@example.co.uk"));
        let conn = open_test_db();
        populate_known_addresses(&conn, "x@MISSING_DOMAIN", "X", r#"[{"address":"Undisclosed recipients","name":""}]"#, "[]", 1, MailDirection::Received).unwrap();
        assert!(address_recency(&conn).unwrap().is_empty());
    }
}
