//! Linking contacts of different address books as one person: only rows in
//! Rave change (the books are never written), read-only books included; the
//! link is logged with the merges and undone on its own; people outlive a
//! book switched off and on; merges and links of contacts already in a
//! person keep one person.

use super::*;
use crate::contacts::address_books::{apply_card, contact_of_card, forget_cards};
use crate::contacts::duplicates::token;
use crate::contacts::merge::{MergeInput, UndoMode};
use crate::contacts::vcard;

const NOW: i64 = 1_800_000_000;

/// A migrated database with a Google book (writable) and a CardDAV book
/// (read-only when `read_only`).
fn two_books(read_only: bool) -> (Connection, i64, i64) {
    let conn = db::pool::open_test_db();
    conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
    conn.execute("INSERT INTO card_books (google_id, remote_id, name, can_write) VALUES (1, 'g', 'Google', 1)", []).unwrap();
    let google = conn.last_insert_rowid();
    conn.execute("INSERT INTO card_books (source_id, remote_id, name, can_write) VALUES (1, 'c', 'iCloud', ?1)", [!read_only as i64]).unwrap();
    let icloud = conn.last_insert_rowid();
    (conn, google, icloud)
}

fn put_card(conn: &Connection, book: i64, href: &str, name: &str, email: &str, phone: &str) -> Contact {
    let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{href}\r\nFN:{name}\r\nEMAIL:{email}\r\nTEL:{phone}\r\nEND:VCARD\r\n");
    conn.execute(
        "INSERT INTO card_objects (book_id, href, url_path, raw) VALUES (?1, ?2, ?2, ?3) ON CONFLICT (book_id, href) DO UPDATE SET raw = excluded.raw",
        params![book, href, raw],
    )
    .unwrap();
    apply_card(conn, book, href, vcard::parse(&raw).as_ref()).unwrap();
    contact_of_card(conn, book, href).unwrap().unwrap()
}

fn own(conn: &Connection, id: &str, name: &str, email: &str) -> Contact {
    let c = Contact { id: id.into(), name: name.into(), email: email.into(), source: "manual".into(), ..Contact::default() };
    db::contacts::upsert_contact(conn, &c).unwrap();
    db::contacts::get_contact(conn, id).unwrap().unwrap()
}

fn input(conn: &Connection, members: &[&str], primary: &str) -> LinkInput {
    let loaded: Vec<Contact> = members.iter().map(|m| db::contacts::get_contact(conn, m).unwrap().unwrap()).collect();
    LinkInput { members: members.iter().map(|m| m.to_string()).collect(), primary: primary.into(), token: token(&loaded) }
}

fn person_of(conn: &Connection, id: &str) -> Option<PersonRef> {
    people(conn).unwrap().remove(id)
}

/// Every card as stored, to see that nothing was written to the books.
fn cards(conn: &Connection) -> Vec<(i64, String, String)> {
    let mut st = conn.prepare("SELECT book_id, href, raw FROM card_objects ORDER BY book_id, href").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Anna in Google and in iCloud: the same phone number, different addresses.
fn annas(conn: &Connection, google: i64, icloud: i64) -> (Contact, Contact) {
    let g = put_card(conn, google, "people/c1", "Anna Berg", "anna@example.com", "+46 70 000 00 01");
    let i = put_card(conn, icloud, "anna.vcf", "Anna Berg", "anna@example.org", "070-000 00 01");
    (g, i)
}

#[test]
fn two_books_contacts_are_suggested_as_linkable_and_linked_without_writing_to_either_book() {
    for read_only in [false, true] {
        let (conn, google, icloud) = two_books(read_only);
        let (g, i) = annas(&conn, google, icloud);
        let view = duplicates::view(&conn).unwrap();
        assert_eq!(view.groups.len(), 1);
        let group = &view.groups[0];
        assert!(group.linkable && !group.mergeable, "read_only {read_only}");
        assert_eq!(group.blocked, Some("books"));
        let stored = cards(&conn);

        let done = link(&conn, &input(&conn, &[&g.id, &i.id], &i.id), None, NOW).unwrap();
        assert_eq!(done.primary.id, i.id);
        assert_eq!(done.members.len(), 2);
        assert_eq!(cards(&conn), stored, "nothing written to the books (read_only {read_only})");
        // Both contacts are still there, as they were, one person now.
        assert_eq!(db::contacts::get_contact(&conn, &g.id).unwrap().unwrap().email, "anna@example.com");
        assert_eq!(person_of(&conn, &i.id), Some(PersonRef { id: done.person.clone(), primary: true }));
        assert_eq!(person_of(&conn, &g.id), Some(PersonRef { id: done.person.clone(), primary: false }));
        // No longer suggested as duplicates.
        assert!(duplicates::view(&conn).unwrap().groups.is_empty());
        // Listed with the merges, undone on its own.
        let recent = merge::recent(&conn, NOW).unwrap();
        assert_eq!((recent[0].kind.as_str(), recent[0].survivor.id.as_str()), ("link", i.id.as_str()));
        assert_eq!(recent[0].removed.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [g.id.as_str()]);
        merge::undo(&conn, done.id, UndoMode::Ask, NOW + 60).unwrap();
        assert!(people(&conn).unwrap().is_empty());
        assert_eq!(cards(&conn), stored);
        assert_eq!(duplicates::view(&conn).unwrap().groups.len(), 1, "suggested again");
        assert_eq!(merge::undo(&conn, done.id, UndoMode::Ask, NOW + 60).err(), Some(UndoError::Gone));
        assert!(!merge::recent(&conn, NOW).unwrap()[0].can_undo);
    }
}

#[test]
fn only_contacts_of_two_or_more_books_are_linked_and_a_stale_preview_is_refused() {
    let (conn, google, icloud) = two_books(false);
    let a = own(&conn, "a", "Bertil Ek", "bertil@example.com");
    let b = own(&conn, "b", "Bertil Ek", "bertil@example.org");
    assert_eq!(link(&conn, &input(&conn, &[&a.id, &b.id], ""), None, NOW).err(), Some(LinkError::NotLinkable));
    let c1 = put_card(&conn, google, "people/1", "Bertil Ek", "bertil@example.net", "+46 8 1");
    let c2 = put_card(&conn, google, "people/2", "Bertil Ek", "ek@example.net", "+46 8 1");
    assert_eq!(link(&conn, &input(&conn, &[&c1.id, &c2.id], ""), None, NOW).err(), Some(LinkError::NotLinkable), "one book: merged there, not linked");
    assert_eq!(link(&conn, &input(&conn, &[&a.id, &c1.id], ""), None, NOW).err(), Some(LinkError::NotLinkable), "Rave's own goes into the card");
    let c3 = put_card(&conn, icloud, "b.vcf", "Bertil Ek", "b@example.net", "+46 8 1");
    let stale = input(&conn, &[&c1.id, &c3.id], "");
    put_card(&conn, icloud, "b.vcf", "Bertil Ek Jr", "b@example.net", "+46 8 1");
    assert_eq!(link(&conn, &stale, None, NOW).err(), Some(LinkError::Stale));
    assert!(matches!(link(&conn, &input(&conn, &[&c1.id], ""), None, NOW), Err(LinkError::Invalid(_))));
    assert!(matches!(link(&conn, &input(&conn, &[&c1.id, &c3.id], "a"), None, NOW), Err(LinkError::Invalid(_))), "primary not a member");
    assert!(people(&conn).unwrap().is_empty());
    assert!(merge::recent(&conn, NOW).unwrap().is_empty());
    // Without a primary: the suggested one.
    let done = link(&conn, &input(&conn, &[&c1.id, &c3.id], ""), Some("run"), NOW).unwrap();
    assert!(done.members.contains(&c1.id) && done.members.contains(&c3.id));
    assert_eq!(merge::recent(&conn, NOW).unwrap()[0].batch.as_deref(), Some("run"));
}

#[test]
fn a_person_outlives_its_book_switched_off_and_on() {
    let (conn, google, icloud) = two_books(true);
    let (g, i) = annas(&conn, google, icloud);
    let done = link(&conn, &input(&conn, &[&g.id, &i.id], &i.id), None, NOW).unwrap();
    // The read-only book off: Google's Anna is a contact of her own meanwhile.
    forget_cards(&conn, icloud).unwrap();
    assert!(person_of(&conn, &g.id).is_none());
    let mut shown = vec![db::contacts::get_contact(&conn, &g.id).unwrap().unwrap()];
    annotate(&conn, &mut shown).unwrap();
    assert!(shown[0].person.is_none());
    // On again: the card comes back with its id, and so does the person.
    let back = put_card(&conn, icloud, "anna.vcf", "Anna Berg", "anna@example.org", "070-000 00 01");
    assert_eq!(back.id, i.id);
    assert_eq!(person_of(&conn, &i.id), Some(PersonRef { id: done.person.clone(), primary: true }));
    assert_eq!(person_of(&conn, &g.id).map(|p| p.primary), Some(false));
}

#[test]
fn linking_a_third_contact_joins_the_person_and_its_undo_leaves_the_first_link() {
    let (conn, google, icloud) = two_books(false);
    conn.execute("INSERT INTO card_books (source_id, remote_id, name, can_write) VALUES (2, 'w', 'Work', 1)", []).unwrap();
    let work = conn.last_insert_rowid();
    let (g, i) = annas(&conn, google, icloud);
    let w = put_card(&conn, work, "a.vcf", "Anna Berg", "anna.berg@example.net", "+46 70 000 00 01");
    let first = link(&conn, &input(&conn, &[&g.id, &i.id], &g.id), None, NOW).unwrap();
    // The suggestion now is the work card with the person's members.
    let view = duplicates::view(&conn).unwrap();
    assert_eq!(view.groups.len(), 1);
    assert_eq!(view.groups[0].members.len(), 3);
    let ids: Vec<&str> = view.groups[0].members.iter().map(|c| c.id.as_str()).collect();
    let second = link(&conn, &input(&conn, &ids, &g.id), None, NOW + 1).unwrap();
    assert_eq!(second.person, first.person, "one person");
    assert_eq!(second.members.len(), 3);
    assert_eq!(person_of(&conn, &w.id).map(|p| p.id), Some(first.person.clone()));
    // Linking only the work card to one member brings the whole person too.
    merge::undo(&conn, second.id, UndoMode::Ask, NOW + 2).unwrap();
    assert!(person_of(&conn, &w.id).is_none());
    assert_eq!(person_of(&conn, &g.id), Some(PersonRef { id: first.person.clone(), primary: true }));
    let third = link(&conn, &input(&conn, &[&w.id, &i.id], &w.id), None, NOW + 3).unwrap();
    assert_eq!((third.person.as_str(), third.members.len()), (first.person.as_str(), 3));
    assert_eq!(person_of(&conn, &w.id).map(|p| p.primary), Some(true));
    assert_eq!(person_of(&conn, &g.id).map(|p| p.primary), Some(false));
    // Undoing the first link now: the third stays (as it was made), only
    // the contacts the first one touched go back to how they were.
    merge::undo(&conn, third.id, UndoMode::Ask, NOW + 4).unwrap();
    merge::undo(&conn, first.id, UndoMode::Ask, NOW + 5).unwrap();
    assert!(people(&conn).unwrap().is_empty());
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM contact_people", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "no empty people left behind");
}

#[test]
fn unlink_and_choosing_the_contact_shown() {
    let (conn, google, icloud) = two_books(false);
    let (g, i) = annas(&conn, google, icloud);
    let done = link(&conn, &input(&conn, &[&g.id, &i.id], &g.id), None, NOW).unwrap();
    assert!(set_primary(&conn, &done.person, &i.id).unwrap());
    assert_eq!(person_of(&conn, &i.id).map(|p| p.primary), Some(true));
    assert_eq!(person_of(&conn, &g.id).map(|p| p.primary), Some(false));
    assert!(!set_primary(&conn, &done.person, "nobody").unwrap());
    assert!(unlink(&conn, &done.person).unwrap());
    assert!(people(&conn).unwrap().is_empty());
    assert!(!unlink(&conn, &done.person).unwrap());
    // Its link is no longer undoable (nothing left to undo).
    assert_eq!(merge::undo(&conn, done.id, UndoMode::Ask, NOW).err(), Some(UndoError::Gone));
}

#[test]
fn the_persons_photo_goes_for_every_address_of_its_contacts() {
    let (conn, google, icloud) = two_books(false);
    let (g, i) = annas(&conn, google, icloud);
    conn.execute("UPDATE contacts SET photo = 'p1' WHERE id = ?1", [&g.id]).unwrap();
    assert!(photos_by_address(&conn).unwrap().is_empty(), "no people, nothing");
    link(&conn, &input(&conn, &[&g.id, &i.id], &i.id), None, NOW).unwrap();
    let mut photos = photos_by_address(&conn).unwrap();
    photos.sort();
    assert_eq!(
        photos,
        [("anna@example.com".to_string(), g.id.clone(), "p1".to_string()), ("anna@example.org".to_string(), g.id.clone(), "p1".to_string())],
        "the primary has none: the first member's with one"
    );
}

#[test]
fn a_merge_into_a_persons_contact_keeps_the_person_and_its_undo_puts_it_back() {
    let (conn, google, icloud) = two_books(false);
    let (g, i) = annas(&conn, google, icloud);
    // Rave's own Anna, with another address: linked into the person with the two cards.
    let r = own(&conn, "r", "Anna Berg", "anna@example.se");
    conn.execute("UPDATE contacts SET phones = '[{\"value\":\"+46 70 000 00 01\",\"types\":[]}]' WHERE id = 'r'", []).unwrap();
    let done = link(&conn, &input(&conn, &[&g.id, &i.id, &r.id], &g.id), None, NOW).unwrap();
    assert_eq!(done.members.len(), 3);
    // Another of Rave's own merged with Rave's own Anna, the new one staying.
    own(&conn, "r2", "Anna Berg", "anna.b@example.se");
    let loaded = [db::contacts::get_contact(&conn, "r").unwrap().unwrap(), db::contacts::get_contact(&conn, "r2").unwrap().unwrap()];
    let m = merge::merge(&conn, &MergeInput { members: vec!["r".into(), "r2".into()], survivor: "r2".into(), token: token(&loaded), fields: None }, None, NOW + 1, false).unwrap();
    assert_eq!(person_of(&conn, "r2").map(|p| p.id), Some(done.person.clone()), "the one that stays takes its place");
    assert!(person_of(&conn, "r").is_none());
    merge::undo(&conn, m.id, UndoMode::Restore, NOW + 2).unwrap();
    assert_eq!(person_of(&conn, "r").map(|p| p.id), Some(done.person.clone()));
    assert!(person_of(&conn, "r2").is_none());
    assert_eq!(person_of(&conn, &g.id).map(|p| p.primary), Some(true));
}

// ---------------------------------------------------------------------------
// Undoing out of order: a later merge or link of the same contacts first
// ---------------------------------------------------------------------------

fn merge_own(conn: &Connection, members: &[&str], survivor: &str, now: i64) -> merge::Merged {
    let loaded: Vec<Contact> = members.iter().map(|m| db::contacts::get_contact(conn, m).unwrap().unwrap()).collect();
    let input = MergeInput { members: members.iter().map(|m| m.to_string()).collect(), survivor: survivor.into(), token: token(&loaded), fields: None };
    merge::merge(conn, &input, None, now, false).unwrap()
}

/// Rave's own Anna with the cards' phone number (linkable with them).
fn own_anna(conn: &Connection, id: &str, email: &str) {
    own(conn, id, "Anna Berg", email);
    conn.execute("UPDATE contacts SET phones = '[{\"value\":\"+46 70 000 00 01\",\"types\":[]}]' WHERE id = ?1", [id]).unwrap();
}

#[test]
fn a_merge_is_not_undone_before_a_later_link_of_its_contact() {
    let (conn, google, icloud) = two_books(false);
    let (g, i) = annas(&conn, google, icloud);
    own_anna(&conn, "r", "anna@example.se");
    own_anna(&conn, "r2", "anna.b@example.se");
    let m = merge_own(&conn, &["r", "r2"], "r", NOW);
    let l = link(&conn, &input(&conn, &[&g.id, &i.id, "r"], &g.id), None, NOW + 1).unwrap();
    // Undoing the merge would take "r" out of the person the link made.
    assert_eq!(merge::undo(&conn, m.id, UndoMode::Restore, NOW + 2).err(), Some(UndoError::Later(l.id)));
    assert_eq!(person_of(&conn, "r").map(|p| p.id), Some(l.person.clone()), "nothing changed");
    assert!(db::contacts::get_contact(&conn, "r2").unwrap().is_none());
    // In order: fine.
    merge::undo(&conn, l.id, UndoMode::Ask, NOW + 3).unwrap();
    merge::undo(&conn, m.id, UndoMode::Restore, NOW + 4).unwrap();
    assert!(people(&conn).unwrap().is_empty());
    assert!(db::contacts::get_contact(&conn, "r2").unwrap().is_some());
}

#[test]
fn a_link_is_not_undone_before_a_later_link_of_the_same_contacts() {
    let (conn, google, icloud) = two_books(false);
    conn.execute("INSERT INTO card_books (source_id, remote_id, name, can_write) VALUES (2, 'w', 'Work', 1)", []).unwrap();
    let work = conn.last_insert_rowid();
    let (g, i) = annas(&conn, google, icloud);
    let w = put_card(&conn, work, "a.vcf", "Anna Berg", "anna.berg@example.net", "+46 70 000 00 01");
    let first = link(&conn, &input(&conn, &[&g.id, &i.id], &g.id), None, NOW).unwrap();
    let second = link(&conn, &input(&conn, &[&i.id, &w.id], &i.id), None, NOW + 1).unwrap();
    assert_eq!(second.members.len(), 3);
    // Undoing the first would leave the second with G and iCloud linked
    // again by its own undo, though the first is undone.
    assert_eq!(merge::undo(&conn, first.id, UndoMode::Ask, NOW + 2).err(), Some(UndoError::Later(second.id)));
    assert_eq!(person_of(&conn, &w.id).map(|p| p.id), Some(first.person.clone()), "nothing changed");
    merge::undo(&conn, second.id, UndoMode::Ask, NOW + 3).unwrap();
    assert!(person_of(&conn, &w.id).is_none());
    assert_eq!(person_of(&conn, &g.id).map(|p| p.id), Some(first.person.clone()));
    merge::undo(&conn, first.id, UndoMode::Ask, NOW + 4).unwrap();
    assert!(people(&conn).unwrap().is_empty());
    // Another person's later link does not hold an undo up.
    let again = link(&conn, &input(&conn, &[&g.id, &i.id], &g.id), None, NOW + 5).unwrap();
    let b1 = put_card(&conn, google, "people/c9", "Bo Ek", "bo@example.com", "+46 8 9");
    let b2 = put_card(&conn, icloud, "bo.vcf", "Bo Ek", "bo@example.org", "+46 8 9");
    link(&conn, &input(&conn, &[&b1.id, &b2.id], &b1.id), None, NOW + 6).unwrap();
    merge::undo(&conn, again.id, UndoMode::Ask, NOW + 7).unwrap();
}

#[test]
fn a_link_is_not_undone_before_a_later_merge_of_a_member() {
    let (conn, google, icloud) = two_books(false);
    let (g, i) = annas(&conn, google, icloud);
    own_anna(&conn, "r", "anna@example.se");
    let l = link(&conn, &input(&conn, &[&g.id, &i.id, "r"], &g.id), None, NOW).unwrap();
    // "r" merged away into another of Rave's own, which takes its place.
    own_anna(&conn, "r2", "anna.b@example.se");
    let m = merge_own(&conn, &["r", "r2"], "r2", NOW + 1);
    assert_eq!(person_of(&conn, "r2").map(|p| p.id), Some(l.person.clone()));
    // Undoing the link would leave "r2" in the person.
    assert_eq!(merge::undo(&conn, l.id, UndoMode::Ask, NOW + 2).err(), Some(UndoError::Later(m.id)));
    assert_eq!(person_of(&conn, &g.id).map(|p| p.id), Some(l.person.clone()), "nothing changed");
    merge::undo(&conn, m.id, UndoMode::Restore, NOW + 3).unwrap();
    merge::undo(&conn, l.id, UndoMode::Ask, NOW + 4).unwrap();
    assert!(people(&conn).unwrap().is_empty());
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM contact_person_members", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}
