//! Writes to the address book a contact is kept in, whichever kind it is: a
//! Google account's (People API, [`super::google`]) or a CardDAV account's
//! ([`super::address_books`]). One dispatch for the contact form, deleting a
//! contact and the writes of linking across books ([`super::book_merge`]).
//!
//! A kind of book whose service is not there (Google not set up on this
//! server, CalDAV accounts off in demo mode) cannot be written to:
//! [`EditError::ReadOnly`].

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::address_books::{self, BookOwner};
use super::google::GoogleContacts;
use super::vcard::{self, Fields};
use crate::calendar::caldav_accounts::edit::EditError;
use crate::calendar::caldav_accounts::CalDavAccounts;
use crate::db;
use crate::db::contacts::Contact;

pub struct Books<'a> {
    pool: &'a db::pool::DbPoolManager,
    google: Option<GoogleContacts<'a>>,
    dav: Option<&'a CalDavAccounts>,
}

/// What a move or a merge carried from a contact it deleted to the contact
/// it went to, of what Rave does not read (taken out again by an undo).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Carried {
    /// A Google person's entries, by field (`urls`, `relations`...).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    /// A Google person's labels (`contactGroups/...`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// A vCard's properties, each with its group's lines (matched by what
    /// they hold, whatever the group is called on the card).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Vec<String>>,
}

impl Carried {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.labels.is_empty() && self.items.is_empty()
    }
}

/// A deleted card to put back in its book.
pub struct Back<'a> {
    /// Its path (CardDAV: it goes back there).
    pub path: &'a str,
    /// Its vCard as it was.
    pub raw: &'a str,
    /// A Google person as it was, whole (`None`: made from `raw`'s fields).
    pub person: Option<&'a Value>,
    /// Marks a Google person made again ([`Books::find_restored`]).
    pub marker: &'a str,
}

/// Where a contact's card is kept and what the book lets Rave do.
#[derive(Debug, Clone)]
pub struct CardPlace {
    pub book: i64,
    pub owner: BookOwner,
    pub href: String,
    /// The card's path on its server (CardDAV; Google: the resource name).
    pub path: String,
    pub can_write: bool,
    /// The card as stored (a Google person as the vCard Rave keeps of it).
    pub raw: String,
}

impl CardPlace {
    /// The card's own fields (not what Rave keeps on its contact only).
    pub fn fields(&self) -> Fields {
        vcard::parse(&self.raw).map(|c| c.fields.cleaned()).unwrap_or_default()
    }
}

/// The card of contact `id` (`None`: Rave's own, or gone).
pub fn card_place(conn: &Connection, id: &str) -> Result<Option<CardPlace>, String> {
    let found: Option<(i64, String, String, bool, String)> = conn
        .query_row(
            "SELECT b.id, o.href, o.url_path, b.can_write, o.raw FROM contacts c JOIN card_books b ON b.id = c.book_id
             JOIN card_objects o ON o.book_id = b.id AND o.href = c.card_href WHERE c.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0, r.get(4)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((book, href, path, can_write, raw)) = found else { return Ok(None) };
    let Some(owner) = address_books::book_owner(conn, book)? else { return Ok(None) };
    Ok(Some(CardPlace { book, owner, href, path, can_write, raw }))
}

impl<'a> Books<'a> {
    pub fn new(pool: &'a db::pool::DbPoolManager, google: Option<GoogleContacts<'a>>, dav: Option<&'a CalDavAccounts>) -> Self {
        Books { pool, google, dav }
    }

    /// With the server's services (those that are set up).
    pub fn global(pool: &'a db::pool::DbPoolManager) -> Books<'a> {
        let google = crate::calendar::google::global().map(|g| GoogleContacts::new(g));
        let dav = crate::calendar::caldav_accounts::global().map(|s| &**s);
        Self::new(pool, google, dav)
    }

    async fn owner(&self, user: &str, book: i64) -> Result<BookOwner, EditError> {
        db::pool::with_user_db(self.pool, user, move |c| address_books::book_owner(c, book))
            .await
            .map_err(EditError::Internal)?
            .ok_or(EditError::NotFound)
    }

    async fn owner_of(&self, user: &str, contact: &str) -> Result<BookOwner, EditError> {
        let id = contact.to_string();
        let book = db::pool::with_user_db(self.pool, user, move |c| db::contacts::get_contact(c, &id))
            .await
            .map_err(EditError::Internal)?
            .and_then(|c| c.book_id)
            .ok_or(EditError::NotFound)?;
        self.owner(user, book).await
    }

    fn google(&self) -> Result<&GoogleContacts<'a>, EditError> {
        self.google.as_ref().ok_or(EditError::ReadOnly)
    }

    fn dav(&self) -> Result<&'a CalDavAccounts, EditError> {
        self.dav.ok_or(EditError::ReadOnly)
    }

    /// A new contact in `book`; the contact made from what the server keeps.
    pub async fn create(&self, user: &str, book: i64, fields: &Fields) -> Result<Contact, EditError> {
        match self.owner(user, book).await? {
            BookOwner::Google(_) => self.google()?.create_contact(self.pool, user, book, fields).await,
            BookOwner::CalDav(_) => self.dav()?.create_contact(user, book, fields).await,
        }
    }

    /// Change an address book's contact to `fields` (only what differs is
    /// written); the contact as stored after.
    pub async fn update(&self, user: &str, contact: &str, fields: &Fields) -> Result<Contact, EditError> {
        match self.owner_of(user, contact).await? {
            BookOwner::Google(_) => self.google()?.update_contact(self.pool, user, contact, fields).await,
            BookOwner::CalDav(_) => self.dav()?.update_contact(user, contact, fields).await,
        }
    }

    /// Delete an address book's contact, at its server too.
    pub async fn delete(&self, user: &str, contact: &str) -> Result<(), EditError> {
        match self.owner_of(user, contact).await? {
            BookOwner::Google(_) => self.google()?.delete_contact(self.pool, user, contact).await,
            BookOwner::CalDav(_) => self.dav()?.delete_contact(user, contact).await,
        }
    }

    /// Delete an address book's contact only as it was read (`etag`, and
    /// `raw` when there is none): a newer copy at its server is not deleted
    /// ([`EditError::Conflict`]; the deletes of a move or a merge).
    pub async fn delete_exact(&self, user: &str, contact: &str, etag: Option<&str>, raw: &str) -> Result<(), EditError> {
        match self.owner_of(user, contact).await? {
            BookOwner::Google(_) => self.google()?.delete_contact_exact(self.pool, user, contact, etag.ok_or(EditError::Conflict)?).await,
            BookOwner::CalDav(_) => self.dav()?.delete_contact_exact(user, contact, etag, raw).await,
        }
    }

    /// Read a contact's card from its server again (stored as a sync
    /// would); its place as it is now (`None`: gone at its server).
    pub async fn reread(&self, user: &str, contact: &str) -> Result<Option<CardPlace>, EditError> {
        let there = match self.owner_of(user, contact).await? {
            BookOwner::Google(_) => self.google()?.reread_contact(self.pool, user, contact).await?,
            BookOwner::CalDav(_) => self.dav()?.reread_contact(user, contact).await?,
        };
        if !there {
            return Ok(None);
        }
        let id = contact.to_string();
        db::pool::with_user_db(self.pool, user, move |c| card_place(c, &id)).await.map_err(EditError::Internal)
    }

    /// Put a deleted card back in `book` (CardDAV: at its old path, as it
    /// was; Google: a new person made from the person kept whole, or from
    /// the vCard's fields, under a new resource name). `any_address`: a
    /// Google person is made also when another contact of the book has all
    /// its addresses (duplicates in one book). Returns the card's href.
    pub async fn restore(&self, user: &str, book: i64, back: &Back<'_>, any_address: bool) -> Result<String, EditError> {
        match self.owner(user, book).await? {
            BookOwner::Google(_) => {
                let fields = vcard::parse(back.raw).map(|c| c.fields.cleaned()).ok_or_else(|| EditError::Invalid("The kept card cannot be read".into()))?;
                self.google()?.make_again(self.pool, user, book, &fields, (back.person, back.marker), any_address).await
            }
            BookOwner::CalDav(_) => self.dav()?.restore_card(user, book, back.path, back.raw).await,
        }
    }

    /// The card an earlier try of [`Books::restore`] made with `marker`
    /// (its answer lost), when there is one: a Google person (a CardDAV card
    /// goes back to its own path, so a try again finds it there).
    pub async fn find_restored(&self, user: &str, book: i64, marker: &str) -> Result<Option<String>, EditError> {
        match self.owner(user, book).await? {
            BookOwner::Google(_) => self.google()?.find_made(self.pool, user, book, marker).await,
            BookOwner::CalDav(_) => Ok(None),
        }
    }

    /// Before a move or a merge deletes contact `from`: what of what Rave
    /// does not read of its card `into` (the contact it goes to) lacks, where
    /// the two are of one kind (one Google account, or CardDAV books), and a
    /// Google person kept whole (to make it again on an undo). Reads only:
    /// the caller keeps the plan, then [`Books::apply_carry`] writes it.
    pub async fn plan_carry(&self, user: &str, from: &str, into: &str) -> Result<(Carried, Option<Value>), EditError> {
        let (f, i) = (self.owner_of(user, from).await?, self.owner_of(user, into).await?);
        match (f, i) {
            (BookOwner::Google(_), BookOwner::Google(_)) => {
                let (person, fields, labels) = self.google()?.plan_extras(self.pool, user, from, Some(into)).await?;
                Ok((Carried { fields, labels, ..Carried::default() }, Some(person)))
            }
            (BookOwner::Google(_), _) => Ok((Carried::default(), Some(self.google()?.plan_extras(self.pool, user, from, None).await?.0))),
            (BookOwner::CalDav(_), BookOwner::CalDav(_)) => Ok((Carried { items: self.dav()?.plan_lines(user, from, into).await?, ..Carried::default() }, None)),
            _ => Ok((Carried::default(), None)),
        }
    }

    /// Write a plan of [`Books::plan_carry`] to `into`: what of it `into`
    /// lacks now (a try again adds nothing twice).
    pub async fn apply_carry(&self, user: &str, into: &str, c: &Carried) -> Result<(), EditError> {
        if c.is_empty() {
            return Ok(());
        }
        match self.owner_of(user, into).await? {
            BookOwner::Google(_) => self.google()?.apply_extras(self.pool, user, into, &c.fields, &c.labels).await,
            BookOwner::CalDav(_) => self.dav()?.add_lines(user, into, &c.items).await,
        }
    }

    /// Take what [`Books::apply_carry`] carried to `into` out of it again
    /// (by the plan: also what a write that failed half-way may have added).
    pub async fn drop_carried(&self, user: &str, into: &str, c: &Carried) -> Result<(), EditError> {
        if c.is_empty() {
            return Ok(());
        }
        match self.owner_of(user, into).await? {
            BookOwner::Google(_) => self.google()?.drop_extras(self.pool, user, into, &c.fields, &c.labels).await,
            BookOwner::CalDav(_) => self.dav()?.drop_lines(user, into, &c.items).await,
        }
    }

    /// Whether Rave can write to a book of this kind here (its service is set up).
    pub fn serves(&self, owner: BookOwner) -> bool {
        match owner {
            BookOwner::Google(_) => self.google.is_some(),
            BookOwner::CalDav(_) => self.dav.is_some(),
        }
    }

    /// Star a Google contact at Google (Google's starred group). Any other
    /// book's contacts are starred in Rave only: nothing to write.
    pub async fn star(&self, user: &str, contact: &str, on: bool) -> Result<(), EditError> {
        match self.owner_of(user, contact).await? {
            BookOwner::Google(_) => self.google()?.set_starred(self.pool, user, contact, on).await,
            BookOwner::CalDav(_) => Ok(()),
        }
    }
}
