//! Merging contacts of one address book there (Contacts → Duplicates,
//! issue #93): two or more contacts of one Google account's book, or of one
//! writable CardDAV book, become one card in that book.
//!
//! The merged card is the one the user built in the review step (the same
//! field choices as a merge of Rave's own; the photo is the card's own).
//! Nothing is written unless every card is as its server has it now: each
//! is read again first, and one changed there since it was shown is
//! reviewed again ([`MergeError::Stale`]). Then the contact that stays is
//! written (Google: `people.updateContact` with its etag; CardDAV: PUT with
//! `If-Match`) and read back, and only when everything chosen is on it are
//! the others deleted from the book (Google: `people.deleteContact`;
//! CardDAV: DELETE with `If-Match`). A write that is refused (a newer copy
//! at the server, no permission) deletes nothing and changes nothing: the
//! user sees why ([`MergeError::Write`]). Contacts of Rave's own in the
//! group are folded into the card (their values in it if chosen) and
//! removed from Rave, as in a merge of Rave's own.
//!
//! Rave's side follows the contact that stays: people in chats linked to
//! the others, their groups, a favourite (a Google contact's star is set at
//! Google), the larger count and the later last-contacted date, and their
//! places in people.
//!
//! Logged as a merge (`contact_merges`, kind `merge`): `before` is the
//! usual snapshot of the members, `after.write` a [`Record`] of kind
//! [`WriteKind::Merge`]: the card that stays as it was, each deleted card as
//! it was (its vCard, groups, chat links, star and counts), and how far the
//! run got. A run that stopped half-way (a delete refused) is `partial`:
//! [`super::finish`] goes on, [`undo`] takes it back.
//!
//! [`undo`] writes the contact that stays back as it was (or, changed since
//! and the user chose to keep that, without what the others brought), puts
//! each deleted card back in the book (CardDAV: at its old path, as it was;
//! Google: a new person with a new resource name, given the contact's old
//! id in Rave so chat links, groups and merges still name it), then Rave's
//! side as it was. An undo that cannot finish leaves the row as it is and
//! can be tried again.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{absent, bring_back, carry_over, drop_carried, mark_undoing, book_name, code, delete_as_read, stored_card, hand_over, kept, load, missing, record_of, report, running, save, store, without, Added, KeptCard, Part, Record, Report, TargetSnap, UndoFail, WriteKind};
use crate::contacts::address_books::{self, BookOwner};
use crate::contacts::books::{card_place, Books};
use crate::contacts::duplicates::{self, MergeFields};
use crate::contacts::merge::{self, MergeError, MergeInput, Merged, Snapshot, UndoError, UndoMode, Undone};
use crate::contacts::people;
use crate::contacts::vcard::{self, Fields};
use crate::db;
use crate::db::contacts::{Contact, Entry, LocalExtra};

/// A merge inside one book on its log row (`after.write.in_book`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Written {
    /// The merged card as the user chose it.
    fields: MergeFields,
    /// The card that stays as read back after the write (an undo compares
    /// it with the card then: changed since?).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    after: String,
    /// Rave's side done: contacts of Rave's own removed, people, what the
    /// card kept in Rave only.
    #[serde(default)]
    rave: bool,
    /// Starred at Google by the merge (another of them was).
    #[serde(default)]
    starred: bool,
}

impl Written {
    /// The card read back forgotten (an undo given up).
    pub(super) fn forget_cards(&mut self) {
        self.after.clear();
    }
}

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

fn to_fields(f: &MergeFields) -> Fields {
    Fields {
        name: f.name.clone(),
        emails: f.emails.clone(),
        phones: f.phones.clone(),
        company: f.company.clone(),
        notes: f.notes.clone(),
        birthday: f.birthday.clone(),
        addresses: f.addresses.clone(),
    }
    .cleaned()
}

fn raw_fields(raw: &str) -> Option<Fields> {
    vcard::parse(raw).map(|c| c.fields.cleaned())
}

/// Whether merging `members` writes to their address book: two or more of
/// them are contacts of one book (the others Rave's own).
pub fn applies(members: &[Contact]) -> bool {
    duplicates::plan(members).0 == Some("same_book")
}

/// What a merge will do, worked out before anything is written.
struct Plan {
    survivor: String,
    snap: Snapshot,
    photos: merge::Photos,
    record: Record,
    /// Each card: its contact, etag and vCard as shown.
    cards: Vec<(String, Option<String>, String)>,
    /// The row of the contact that stays (the log row's `after`).
    after: serde_json::Map<String, Value>,
}

fn prepare(conn: &Connection, input: &MergeInput, serves: (bool, bool)) -> Result<Plan, MergeError> {
    let mut ids: Vec<String> = Vec::new();
    for m in &input.members {
        if !ids.contains(m) {
            ids.push(m.clone());
        }
    }
    if ids.len() < 2 || ids.len() > merge::MAX_MEMBERS || !ids.contains(&input.survivor) {
        return Err(MergeError::Invalid(format!("Merge 2 to {} contacts, one of them the one that stays", merge::MAX_MEMBERS)));
    }
    let mut members = Vec::new();
    for id in &ids {
        members.push(db::contacts::get_contact(conn, id)?.ok_or(MergeError::Stale)?);
    }
    if duplicates::token(&members) != input.token {
        return Err(MergeError::Stale);
    }
    if !applies(&members) {
        return Err(MergeError::NotOwn);
    }
    let survivor = members.iter().find(|c| c.id == input.survivor).ok_or(MergeError::Stale)?;
    if survivor.book_id.is_none() {
        return Err(MergeError::Invalid("The contact that stays must be one of the address book's".into()));
    }
    let mut fields = merge::checked(input.fields.clone().unwrap_or_else(|| duplicates::default_fields(&members, &input.survivor)), &members)?;
    // The card keeps its own photo (Rave does not write photos to a book).
    fields.photo_from = String::new();
    let main = fields.emails.first().map(|e| e.value.clone()).unwrap_or_default();
    if !main.is_empty() {
        let holders: Vec<String> = {
            let mut st = conn.prepare("SELECT id FROM contacts WHERE email = ?1 COLLATE NOCASE").map_err(sql)?;
            st.query_map([&main], |r| r.get(0)).map_err(sql)?.collect::<Result<_, _>>().map_err(sql)?
        };
        if holders.iter().any(|h| !ids.contains(h)) {
            return Err(MergeError::AddressTaken);
        }
    }

    let mut parts = Vec::new();
    let mut cards = Vec::new();
    // The one that stays first, then the others in the order given.
    let mut order: Vec<&Contact> = members.iter().filter(|c| c.book_id.is_some()).collect();
    order.sort_by_key(|c| c.id != input.survivor);
    for c in order {
        let place = card_place(conn, &c.id)?.ok_or(MergeError::Stale)?;
        let served = match place.owner {
            BookOwner::Google(_) => serves.0,
            BookOwner::CalDav(_) => serves.1,
        };
        if !place.can_write || !served {
            return Err(MergeError::ReadOnly);
        }
        let (etag, raw) = stored_card(conn, &c.id)?.ok_or(MergeError::Stale)?;
        cards.push((c.id.clone(), etag.clone(), raw.clone()));
        let stays = c.id == input.survivor;
        let mut p = Part {
            id: c.id.clone(),
            name: if c.name.is_empty() { c.email.clone() } else { c.name.clone() },
            book: Some(place.book),
            book_name: book_name(conn, place.book)?,
            role: if stays { "write" } else { "move" }.into(),
            state: "pending".into(),
            shown: Some((etag, raw)),
            ..Part::default()
        };
        if stays {
            // The card as it was, to write back on an undo.
            p.card = Some(KeptCard { href: place.href.clone(), path: place.path.clone(), raw: place.raw.clone(), google: matches!(place.owner, BookOwner::Google(_)), ..KeptCard::default() });
        }
        parts.push(p);
    }
    let (snap, photos) = merge::snapshot(conn, &ids)?;
    let after = merge::row_map(conn, &input.survivor)?.ok_or(MergeError::Stale)?;
    let in_book = Written { fields, ..Written::default() };
    let record = Record { kind: WriteKind::Merge, parts, target: TargetSnap::default(), in_book: Some(in_book), undoing: false };
    Ok(Plan { survivor: input.survivor.clone(), snap, photos, record, cards, after })
}

/// Merge contacts of one address book there (see the module docs). `Err`:
/// nothing was changed. A run whose deletes did not all happen gives the
/// merge and a `partial` report (finish or undo it under Recent merges).
pub async fn merge(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, input: MergeInput, now: i64) -> Result<(Merged, Report), MergeError> {
    let _running = running(pool, user).ok_or(MergeError::Busy)?;
    let serves = (books.serves(BookOwner::Google(0)), books.serves(BookOwner::CalDav(0)));
    let plan = db::pool::with_user_db(pool, user, move |c| Ok(prepare(c, &input, serves))).await??;
    // Each card as its server has it now: one changed there since it was
    // shown is reviewed again; nothing is written.
    for (id, etag, raw) in &plan.cards {
        match books.reread(user, id).await {
            Ok(Some(_)) => {}
            Ok(None) => return Err(MergeError::Stale),
            Err(e) => return Err(MergeError::Write(code(&e))),
        }
        let cid = id.clone();
        let now_card = db::pool::with_user_db(pool, user, move |c| stored_card(c, &cid)).await?;
        let same = match (&now_card, etag) {
            (Some((Some(a), _)), Some(b)) => a == b,
            (Some((_, r)), _) => r == raw,
            (None, _) => false,
        };
        if !same {
            return Err(MergeError::Stale);
        }
    }
    let Plan { survivor, snap, photos, mut record, after, .. } = plan;
    let (row_survivor, row_record) = (survivor.clone(), record.clone());
    let id = db::pool::with_user_db(pool, user, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        let mut after = after;
        after.insert("write".into(), serde_json::to_value(&row_record).map_err(|e| e.to_string())?);
        tx.execute(
            "INSERT INTO contact_merges (batch, created_at, survivor, before, after, state, kind) VALUES (NULL, ?1, ?2, ?3, ?4, 'partial', 'merge')",
            params![now, row_survivor, serde_json::to_string(&snap).map_err(|e| e.to_string())?, Value::Object(after).to_string()],
        )
        .map_err(sql)?;
        let id = tx.last_insert_rowid();
        merge::keep_photos(&tx, id, photos)?;
        merge::prune_log(&tx, now)?;
        tx.commit().map_err(sql)?;
        Ok(id)
    })
    .await?;
    run(books, pool, user, id, &mut record).await?;

    let stays = record.write_part().cloned().unwrap_or_default();
    if stays.state == "pending" {
        // The contact that stays was not written: when its card is as it
        // was, nothing happened and the merge is not logged.
        let old = stays.card.as_ref().and_then(|k| raw_fields(&k.raw));
        let unchanged = match books.reread(user, &survivor).await {
            Ok(Some(place)) => old.is_some_and(|o| o == place.fields()),
            _ => false,
        };
        if unchanged {
            db::pool::with_user_db(pool, user, move |c| c.execute("DELETE FROM contact_merges WHERE id = ?1", [id]).map(|_| ()).map_err(sql)).await?;
            return Err(MergeError::Write(stays.error));
        }
    }
    let sid = survivor.clone();
    let contact = db::pool::with_user_db(pool, user, move |c| db::contacts::get_contact(c, &sid)).await?.ok_or(MergeError::Stale)?;
    let removed = record.parts.iter().filter(|p| p.role == "move").map(|p| p.id.clone()).collect();
    tracing::info!(merge = id, failed = record.failed(), "Contacts merged in their address book");
    Ok((Merged { id, survivor: contact, removed }, report(id, &record)))
}

/// Do what is left of a merge inside one book (also [`super::finish`]):
/// write the contact that stays (if not yet), then delete the others.
pub(super) async fn run(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record) -> Result<(), String> {
    for p in &mut r.parts {
        p.error.clear();
    }
    let Some(into_n) = r.parts.iter().position(|p| p.role == "write") else { return Ok(()) };
    // An undo that stopped half-way is undone again, not finished.
    if r.undoing || r.parts.iter().any(|p| p.state == "restored") {
        r.parts[into_n].error = "undoing".into();
        return save(pool, user, id, r).await;
    }
    if r.parts[into_n].state == "pending" {
        // Not written over when changed at its server since it was shown
        // (unless by this merge's own write that was not all kept).
        let ours = r.in_book.as_ref().map(|w| w.after.clone()).unwrap_or_default();
        match as_shown(books, pool, user, &r.parts[into_n], &ours).await {
            Ok(true) => write_survivor(books, pool, user, id, r, into_n).await?,
            Ok(false) => r.parts[into_n].error = "changed".into(),
            Err(e) => r.parts[into_n].error = e,
        }
    }
    if r.parts[into_n].state != "written" {
        return save(pool, user, id, r).await;
    }
    let into = r.parts[into_n].id.clone();
    let google_into = r.parts[into_n].card.as_ref().is_some_and(|k| k.google);
    for n in 0..r.parts.len() {
        if r.parts[n].role != "move" || !matches!(r.parts[n].state.as_str(), "pending" | "deleting") {
            continue;
        }
        let m = r.parts[n].id.clone();
        match as_shown(books, pool, user, &r.parts[n], "").await {
            Ok(true) => {}
            // Changed since it was shown: its change is not in the merged
            // card, so it is not deleted (undo the merge and merge again).
            Ok(false) => {
                r.parts[n].error = "changed".into();
                save(pool, user, id, r).await?;
                continue;
            }
            Err(e) if e == "gone" => {
                r.parts[n].state = absent(&r.parts[n]).into();
                save(pool, user, id, r).await?;
                continue;
            }
            Err(e) => {
                r.parts[n].error = e;
                save(pool, user, id, r).await?;
                continue;
            }
        }
        let (mid, target, prev, snap) = (m.clone(), into.clone(), r.parts[n].card.clone(), r.target.clone());
        let (card, snap) = db::pool::with_user_db(pool, user, move |c| hand_over(c, &mid, &target, prev, snap, google_into)).await?;
        r.target = snap;
        r.parts[n].card = card;
        // What Rave does not read of it (a Google person's websites,
        // relations, labels...; a vCard's other lines) to the contact that
        // stays, so the delete loses none of it.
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
    save(pool, user, id, r).await
}

/// Read part `p`'s card from its server again: whether it is as the user
/// saw it (the same etag, or vCard when there is none), or as this merge
/// wrote it (`ours`, a vCard read back). `Err`: the part's error (`gone`:
/// not at its server).
async fn as_shown(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, p: &Part, ours: &str) -> Result<bool, String> {
    match books.reread(user, &p.id).await {
        Ok(Some(_)) => {}
        Ok(None) => return Err("gone".into()),
        Err(e) => return Err(code(&e)),
    }
    let id = p.id.clone();
    let Some((etag, raw)) = db::pool::with_user_db(pool, user, move |c| stored_card(c, &id)).await? else { return Err("gone".into()) };
    let same = match &p.shown {
        Some((Some(a), _)) if etag.is_some() => etag.as_deref() == Some(a.as_str()),
        Some((_, shown)) => *shown == raw,
        // A row from before the etag was kept: nothing to compare with.
        None => true,
    };
    Ok(same || (!ours.is_empty() && raw_fields(ours).is_some_and(|f| Some(f) == raw_fields(&raw))))
}

/// Write the merged card to the contact that stays, read it back, and when
/// everything chosen is on it do Rave's side. A part error otherwise.
async fn write_survivor(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, r: &mut Record, n: usize) -> Result<(), String> {
    let into = r.parts[n].id.clone();
    let Some(mut w) = r.in_book.clone() else {
        r.parts[n].error = "invalid".into();
        return Ok(());
    };
    let wanted = to_fields(&w.fields);
    if let Err(e) = books.update(user, &into, &wanted).await {
        r.parts[n].error = code(&e);
        return Ok(());
    }
    let (_, country) = load(pool, user, Vec::new()).await?;
    let sid = into.clone();
    let Some(place) = db::pool::with_user_db(pool, user, move |c| card_place(c, &sid)).await? else {
        r.parts[n].error = "gone".into();
        return Ok(());
    };
    let have = place.fields();
    let left = missing(&have, std::slice::from_ref(&wanted), country.as_deref(), false);
    if !(left.emails.is_empty() && left.phones.is_empty() && left.addresses.is_empty()) {
        // Written, but not all of it kept: nothing is deleted (it stays
        // pending; an undo writes the card back as it was).
        w.after = place.raw.clone();
        r.in_book = Some(w);
        r.parts[n].error = "not_kept".into();
        return save(pool, user, id, r).await;
    }
    w.after = place.raw;
    r.parts[n].state = "written".into();
    r.in_book = Some(w.clone());
    save(pool, user, id, r).await?;

    // Rave's side: contacts of Rave's own in the group folded in, places in
    // people, what the card kept in Rave only (now on the card if chosen).
    let others: Vec<String> = r.parts.iter().filter(|p| p.role == "move").map(|p| p.id.clone()).collect();
    let google = r.parts[n].card.as_ref().is_some_and(|k| k.google);
    let (sid, snap) = (into.clone(), r.target.clone());
    let (snap, star) = db::pool::with_user_db(pool, user, move |c| rave_side(c, id, &sid, &others, snap, google)).await?;
    r.target = snap;
    if star {
        match books.star(user, &into, true).await {
            Ok(()) => w.starred = true,
            Err(e) => tracing::warn!(error = ?e, "Contacts merged at Google, the star not set"),
        }
    }
    w.rave = true;
    r.in_book = Some(w);
    save(pool, user, id, r).await
}

/// Rave's side of a merge inside one book (one transaction): the group's
/// contacts of Rave's own (not `cards`) given to `into` and removed, every
/// other's place in people to `into`, and what `into` kept in Rave only
/// cleared (the merged card has what was chosen). Gives `true` when a
/// Google card is to be starred at Google (another of them was).
fn rave_side(conn: &Connection, id: i64, into: &str, cards: &[String], mut snap: TargetSnap, google: bool) -> Result<(TargetSnap, bool), String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let before: String = tx.query_row("SELECT before FROM contact_merges WHERE id = ?1", [id], |r| r.get(0)).map_err(sql)?;
    let s: Snapshot = serde_json::from_str(&before).map_err(|e| e.to_string())?;
    let all: Vec<String> = s.members.iter().map(|m| merge::str_of(&m.row, "id").to_string()).filter(|m| m != into).collect();
    let own: Vec<String> = all.iter().filter(|m| !cards.contains(m)).cloned().collect();
    let target = db::contacts::get_contact(&tx, into)?.ok_or("The contact that stays is gone")?;
    if snap.counts.is_none() {
        snap.counts = Some((target.contact_count, target.last_contacted.clone()));
    }
    let mut favourite = false;
    let mut count = target.contact_count;
    let mut last = target.last_contacted.clone();
    for o in &all {
        let Some(c) = db::contacts::get_contact(&tx, o)? else { continue };
        favourite |= c.is_favorite;
        count = count.max(c.contact_count);
        last = [last, c.last_contacted.clone()].into_iter().flatten().max();
    }
    for o in &own {
        let theirs = merge::groups_of(&tx, into)?;
        for g in merge::groups_of(&tx, o)?.into_iter().filter(|g| !theirs.contains(g)) {
            tx.execute("INSERT OR IGNORE INTO contact_group_members (group_id, contact_id) VALUES (?1, ?2)", params![g, into]).map_err(sql)?;
            if !snap.groups_added.contains(&g) {
                snap.groups_added.push(g);
            }
        }
        tx.execute("UPDATE chat_contact_links SET contact_id = ?2 WHERE contact_id = ?1", params![o, into]).map_err(sql)?;
        tx.execute("DELETE FROM contact_group_members WHERE contact_id = ?1", [o]).map_err(sql)?;
        tx.execute("DELETE FROM contact_photos WHERE contact_id = ?1", [o]).map_err(sql)?;
        tx.execute("DELETE FROM contacts WHERE id = ?1", [o]).map_err(sql)?;
    }
    tx.execute("UPDATE contacts SET contact_count = ?2, last_contacted = ?3 WHERE id = ?1", params![into, count, last]).map_err(sql)?;
    // A Google contact's star is Google's: set there (by the caller).
    let star = favourite && !target.is_favorite;
    if star && !google {
        tx.execute("UPDATE contacts SET is_favorite = 1 WHERE id = ?1", [into]).map_err(sql)?;
        snap.starred = true;
    }
    people::merged(&tx, into, &all)?;
    address_books::set_local_extra(&tx, into, None)?;
    tx.commit().map_err(sql)?;
    Ok((snap, star && google))
}

// ---------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------

/// Whether log row `id` is a merge inside one book (undone with [`undo`]).
pub fn is_in_book(conn: &Connection, id: i64) -> Result<bool, String> {
    let after: Option<String> = conn.query_row("SELECT after FROM contact_merges WHERE id = ?1 AND kind = 'merge'", [id], |r| r.get(0)).optional().map_err(sql)?;
    Ok(after.as_deref().and_then(record_of).is_some_and(|r| r.kind == WriteKind::Merge))
}

/// The log row as an undo needs it.
type Loaded = (String, Snapshot, Record);

fn load_row(conn: &Connection, id: i64, now: i64) -> Result<Result<Loaded, UndoError>, String> {
    let row: Option<(String, String, String, String, i64)> = conn
        .query_row("SELECT survivor, before, after, state, created_at FROM contact_merges WHERE id = ?1 AND kind = 'merge'", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .optional()
        .map_err(sql)?;
    let Some((survivor, before, after, state, created_at)) = row else { return Ok(Err(UndoError::NotFound)) };
    let Some(record) = record_of(&after).filter(|r| r.kind == WriteKind::Merge) else { return Ok(Err(UndoError::NotFound)) };
    // An undo that did not finish can be finished also after the window
    // (the row and its cards are kept for it).
    if !(state == "done" || state == "partial") || (created_at < now - merge::KEEP_SECS && !record.undoing) {
        return Ok(Err(UndoError::Gone));
    }
    let snap: Snapshot = serde_json::from_str(&before).map_err(|e| e.to_string())?;
    let all: Vec<String> = snap.members.iter().map(|m| merge::str_of(&m.row, "id").to_string()).collect();
    if let Some(later) = merge::later_change(conn, id, &all, !snap.people.is_empty())? {
        return Ok(Err(UndoError::Later(later)));
    }
    Ok(Ok((survivor, snap, record)))
}

/// The email addresses, phone numbers and postal addresses the others
/// brought that the contact that stays did not have (`old`).
fn brought(old: &Fields, r: &Record, snap: &Snapshot, survivor: &str, country: Option<&str>) -> Added {
    let mut others: Vec<Fields> = r.parts.iter().filter(|p| p.role == "move").filter_map(|p| p.card.as_ref().and_then(|k| raw_fields(&k.raw))).collect();
    for m in snap.members.iter().filter(|m| merge::str_of(&m.row, "id") != survivor) {
        others.push(Fields { emails: merge::row_addresses(&m.row).into_iter().map(|a| Entry::from(a.as_str())).collect(), ..Fields::default() });
    }
    let a = missing(old, &others, country, false);
    Added { emails: a.emails, phones: a.phones, addresses: a.addresses, ..Added::default() }
}

/// Undo merge `id` made inside one address book (see the module docs).
/// `mode`: what to do with a contact that stays changed since the merge
/// ([`UndoError::Changed`] without one).
pub async fn undo(books: &Books<'_>, pool: &db::pool::DbPoolManager, user: &str, id: i64, mode: UndoMode, now: i64) -> Result<Undone, UndoFail> {
    let _running = running(pool, user).ok_or(UndoFail::Busy)?;
    let (survivor, snap, mut r) = db::pool::with_user_db(pool, user, move |c| load_row(c, id, now)).await?.map_err(UndoFail::Undo)?;
    let (_, country) = load(pool, user, Vec::new()).await?;
    let country = country.as_deref();
    for p in &mut r.parts {
        p.error.clear();
    }
    let Some(n) = r.parts.iter().position(|p| p.role == "write") else { return Err(UndoFail::Undo(UndoError::NotFound)) };
    let w = r.in_book.clone().unwrap_or_default();

    // The contact that stays first: a change since is asked about before
    // anything is written.
    if r.parts[n].state != "restored" {
        let old = r.parts[n].card.as_ref().and_then(|k| raw_fields(&k.raw));
        let Some(old) = old else {
            r.parts[n].error = "expired".into();
            save(pool, user, id, &r).await?;
            return Err(UndoFail::Partial(report(id, &r)));
        };
        let place = match books.reread(user, &survivor).await {
            Ok(Some(p)) => p,
            Ok(None) => return Err(UndoFail::Undo(UndoError::SurvivorGone(None))),
            Err(e) => {
                r.parts[n].error = code(&e);
                save(pool, user, id, &r).await?;
                return Err(UndoFail::Partial(report(id, &r)));
            }
        };
        let now_fields = place.fields();
        if now_fields != old {
            // Changed since the merge wrote it; or the merge's write did not
            // end with a read-back (Google merged it with a change made there
            // meanwhile, or the answer was lost): not known to be this
            // merge's alone, so asked about too.
            let changed = raw_fields(&w.after).is_none_or(|f| f != now_fields);
            if changed && mode == UndoMode::Ask {
                return Err(UndoFail::Undo(UndoError::Changed));
            }
            let target = if changed && mode == UndoMode::Keep { without(&now_fields, &brought(&old, &r, &snap, &survivor, country), country) } else { old };
            if target != now_fields {
                // From here on the row and its cards are kept until this undo finishes.
                mark_undoing(pool, user, id, &mut r).await?;
                if let Err(e) = books.update(user, &survivor, &target).await {
                    r.parts[n].error = code(&e);
                    save(pool, user, id, &r).await?;
                    return Err(UndoFail::Partial(report(id, &r)));
                }
                // Read back: what the others brought must be gone from it, or
                // their cards put back would be taken for it.
                if let Ok(Some(back)) = books.reread(user, &survivor).await
                    && !kept(&back.fields(), &brought(&target, &r, &snap, &survivor, country), country).is_empty()
                {
                    r.parts[n].error = "not_kept".into();
                    save(pool, user, id, &r).await?;
                    return Err(UndoFail::Partial(report(id, &r)));
                }
            }
        }
        // What the others carried to it (of what Rave does not read) out again.
        if !drop_carried(books, pool, user, id, &mut r, &survivor).await? {
            return Err(UndoFail::Partial(report(id, &r)));
        }
        r.parts[n].state = "restored".into();
        save(pool, user, id, &r).await?;
    }

    // The deleted cards back in the book, with their ids in Rave.
    for m in 0..r.parts.len() {
        if r.parts[m].role != "move" || r.parts[m].state == "restored" {
            continue;
        }
        bring_back(books, pool, user, id, &mut r, m, (&survivor, true)).await?;
    }
    let mut restored: Vec<String> = r.parts.iter().filter(|p| p.role == "move" && p.state == "restored").map(|p| p.id.clone()).collect();
    if r.parts.iter().any(|p| !p.error.is_empty()) {
        return Err(UndoFail::Partial(report(id, &r)));
    }
    if w.starred
        && let Err(e) = books.star(user, &survivor, false).await
    {
        tracing::warn!(error = ?e, "Merge undone, the star at Google not taken off");
    }

    // Rave's side as it was: contacts of Rave's own back, people, groups,
    // star, counts, what the card kept in Rave only.
    let (sid, rec) = (survivor.clone(), r.clone());
    let back = db::pool::with_user_db(pool, user, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        let mut back = Vec::new();
        if rec.in_book.as_ref().is_some_and(|w| w.rave) {
            let cards: Vec<&str> = rec.parts.iter().map(|p| p.id.as_str()).collect();
            for m in snap.members.iter().filter(|m| !cards.contains(&merge::str_of(&m.row, "id"))) {
                match merge::put_back_removed(&tx, id, &sid, m) {
                    Ok(mid) => back.push(mid),
                    Err(UndoError::AddressTaken) => return Ok(Err(UndoError::AddressTaken)),
                    Err(e) => return Err(format!("{e:?}")),
                }
            }
            let all: Vec<String> = snap.members.iter().map(|m| merge::str_of(&m.row, "id").to_string()).collect();
            people::unmerged(&tx, &all, &snap.people, now)?;
            if let Some(own) = snap.members.iter().find(|m| merge::str_of(&m.row, "id") == sid) {
                let extra = LocalExtra::from_column(own.row.get("local_extra").and_then(Value::as_str));
                address_books::set_local_extra(&tx, &sid, extra.as_ref())?;
            }
        }
        for g in &rec.target.groups_added {
            tx.execute("DELETE FROM contact_group_members WHERE group_id = ?1 AND contact_id = ?2", params![g, sid]).map_err(sql)?;
        }
        if rec.target.starred {
            tx.execute("UPDATE contacts SET is_favorite = 0 WHERE id = ?1", [&sid]).map_err(sql)?;
        }
        if let Some((count, last)) = &rec.target.counts {
            tx.execute("UPDATE contacts SET contact_count = ?2, last_contacted = ?3 WHERE id = ?1", params![sid, count, last]).map_err(sql)?;
        }
        store(&tx, id, &rec)?;
        tx.execute("UPDATE contact_merges SET state = 'undone' WHERE id = ?1", [id]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(Ok(back))
    })
    .await?
    .map_err(UndoFail::Undo)?;
    restored.extend(back);
    let sid = survivor.clone();
    let survivor = db::pool::with_user_db(pool, user, move |c| db::contacts::get_contact(c, &sid)).await?;
    tracing::info!(merge = id, restored = restored.len(), "Merge inside an address book undone");
    Ok(Undone { survivor, restored })
}

#[cfg(test)]
#[path = "in_book_tests.rs"]
mod tests;
