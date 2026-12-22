//! Linking with writes to the address books against the in-process fakes of
//! a CardDAV server ([`address_books::tests`]) and Google's People API
//! ([`super::super::google::tests`]): fill in both, move into one book,
//! read-only books, a partial run finished, and undo of each.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::calendar::caldav_accounts::{AddInput, CalDavAccounts};
use crate::contacts::merge;
use crate::calendar::google::GoogleCalendar;
use crate::calendar::http::{CalendarHttp, PrivateHosts};
use crate::contacts::address_books::tests as dav_fake;
use crate::contacts::google::tests as google_fake;
use crate::contacts::google::{GoogleContacts, Photos};
use crate::db::contacts::Kind;
use crate::secret_box::SecretBox;

pub(super) const USER: &str = dav_fake::USER;
const ALL_SCOPES: &str = "openid email https://www.googleapis.com/auth/calendar https://www.googleapis.com/auth/contacts";

const ALICE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:alice\r\nFN:Alice Example\r\nN:Example;Alice;;;\r\n\
EMAIL;TYPE=INTERNET:alice@example.com\r\nTEL;TYPE=CELL:+46 70 111 11 11\r\nEND:VCARD\r\n";
const ALICE_WORK: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:alice-work\r\nFN:Alice Example\r\nN:Example;Alice;;;\r\n\
EMAIL;TYPE=INTERNET;TYPE=WORK:alice@work.example\r\nTEL;TYPE=WORK:+46 8 222 22 22\r\nORG:Example AB\r\nEND:VCARD\r\n";

pub(super) fn alice_at_google() -> serde_json::Value {
    json!({
        "names": [{ "displayName": "Alice Example", "givenName": "Alice", "familyName": "Example", "metadata": { "primary": true } }],
        "emailAddresses": [{ "value": "alice@work.example", "type": "work" }],
        // Her mobile written another way, and a work number.
        "phoneNumbers": [{ "value": "070-111 11 11", "type": "mobile" }, { "value": "+46 8 222 22 22", "type": "work" }],
        "organizations": [{ "name": "Example AB" }]
    })
}

pub(super) fn now() -> i64 {
    crate::calendar::subscriptions::now()
}

/// A CardDAV fake with these cards only.
pub(super) async fn dav_with(cards: &[(&str, &str)], writable: bool) -> (String, dav_fake::Shared) {
    let (base, fake) = dav_fake::serve().await;
    {
        let mut s = fake.lock().unwrap();
        s.cards.clear();
        for (name, data) in cards {
            s.put(name, data);
        }
        s.writable = writable;
    }
    (base, fake)
}

pub(super) struct Fx {
    _tmp: tempfile::TempDir,
    pub(super) pool: Arc<db::pool::DbPoolManager>,
    svc: Arc<CalDavAccounts>,
    g: GoogleCalendar,
    api: String,
    pub(super) google: google_fake::Shared,
    photos: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl Fx {
    pub(super) async fn new(people: &[(&str, serde_json::Value)]) -> Fx {
        let mut mock = google_fake::Mock::default();
        for (id, p) in people {
            mock.put(id, p.clone());
        }
        let (api, google) = google_fake::serve(mock).await;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_string_lossy().to_string();
        crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
        let pool = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
        db::pool::with_user_db(&pool, USER, |c| {
            c.execute(
                "INSERT INTO google_accounts (id, email, refresh_token_enc, access_token, access_expires, scopes) VALUES (1, 'me@example.com', x'00', 'token', 9999999999, ?1)",
                [ALL_SCOPES],
            )
            .map_err(|e| e.to_string())
        })
        .await
        .unwrap();
        let http = CalendarHttp::new(PrivateHosts::parse("127.0.0.1/32").unwrap()).unwrap();
        let svc = Arc::new(CalDavAccounts::new(http, SecretBox::derive(&[5u8; 32], "calendar-source-secret", false), Arc::clone(&pool)));
        let g = GoogleCalendar::for_tests("http://127.0.0.1:9");
        Fx { _tmp: tmp, pool, svc, g, api, google, photos: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub(super) fn people(&self) -> GoogleContacts<'_> {
        GoogleContacts::with_api(&self.g, &self.api, Photos::Map(Arc::clone(&self.photos)))
    }

    pub(super) fn books(&self) -> Books<'_> {
        Books::new(&self.pool, Some(self.people()), Some(&self.svc))
    }

    pub(super) async fn google_on(&self) {
        assert!(!self.people().set_enabled(&self.pool, USER, 1, true, true).await.unwrap());
        self.people().sync_account(&self.pool, USER, 1).await.unwrap();
    }

    pub(super) async fn add_dav(&self, base: &str) -> i64 {
        let input = AddInput {
            url: base.into(),
            username: dav_fake::LOGIN.into(),
            password: dav_fake::PASSWORD.into(),
            name: Some("Server".into()),
            preset: Some("other".into()),
            refresh_minutes: None,
            calendars: true,
            contacts: false,
        };
        let id = self.svc.add(USER, input).await.unwrap();
        self.svc.set_contacts(USER, id, true).await.unwrap();
        self.sync_dav(id).await;
        id
    }

    pub(super) async fn sync_dav(&self, id: i64) {
        assert!(self.svc.claim(USER, id));
        let r = self.svc.sync_claimed(USER, id).await;
        self.svc.release(USER, id);
        r.unwrap();
    }

    pub(super) async fn db<T: Send + 'static>(&self, f: impl FnOnce(&Connection) -> Result<T, String> + Send + 'static) -> T {
        db::pool::with_user_db(&self.pool, USER, f).await.unwrap()
    }

    pub(super) async fn by_email(&self, email: &str) -> Option<Contact> {
        let email = email.to_string();
        self.db(move |c| db::contacts::get_contact_by_email(c, &email)).await
    }

    pub(super) async fn by_id(&self, id: &str) -> Option<Contact> {
        let id = id.to_string();
        self.db(move |c| db::contacts::get_contact(c, &id)).await
    }

    async fn link(&self, members: &[&str], primary: &str, kind: WriteKind) -> Result<(Linked, Report), WriteError> {
        let ids: Vec<String> = members.iter().map(|m| m.to_string()).collect();
        let lookup = ids.clone();
        let token = self
            .db(move |c| {
                let mut all = Vec::new();
                for id in &lookup {
                    all.push(db::contacts::get_contact(c, id)?.unwrap());
                }
                Ok(duplicates::token(&all))
            })
            .await;
        let input = LinkInput { members: ids, primary: primary.into(), token };
        link_and_write(&self.books(), &self.pool, USER, input, kind, now()).await
    }

    async fn undo(&self, id: i64) -> Result<(Undone, Vec<String>), UndoFail> {
        undo(&self.books(), &self.pool, USER, id, now()).await
    }

    pub(super) fn person(&self, id: &str) -> serde_json::Value {
        self.google.lock().unwrap().person(id)
    }
}

pub(super) fn values(p: &serde_json::Value, field: &str) -> Vec<String> {
    p[field].as_array().map(|a| a.iter().filter_map(|v| v["value"].as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn part<'a>(r: &'a Report, id: &str) -> &'a PartView {
    r.parts.iter().find(|p| p.id == id).unwrap()
}

pub(super) fn card(fake: &dav_fake::Shared, name: &str) -> Option<String> {
    fake.lock().unwrap().cards.get(name).map(|c| c.data.clone())
}

// ---------------------------------------------------------------------------
// What a card lacks
// ---------------------------------------------------------------------------

fn fields(name: &str, emails: &[&str], phones: &[&str], company: &str) -> Fields {
    Fields {
        name: name.into(),
        emails: emails.iter().map(|e| Entry::from(*e)).collect(),
        phones: phones.iter().map(|p| Entry::from(*p)).collect(),
        company: company.into(),
        ..Fields::default()
    }
}

#[test]
fn only_what_a_card_lacks_is_added_and_its_own_values_are_never_overwritten() {
    let card = fields("Alice Example", &["Alice@Example.com"], &["+46 70 111 11 11"], "");
    let other = fields("Alice E.", &["alice@example.com", "alice@work.example"], &["070-111 11 11", "+46 8 222 22 22"], "Example AB");
    let add = missing(&card, &[other.clone(), other], Some("46"), true);
    // Another case of an address and another way of writing a number are the same.
    assert_eq!(add.emails.iter().map(|e| e.value.as_str()).collect::<Vec<_>>(), ["alice@work.example"]);
    assert_eq!(add.phones.iter().map(|e| e.value.as_str()).collect::<Vec<_>>(), ["+46 8 222 22 22"]);
    // The name it has stays; the company it lacks is filled in.
    assert_eq!((add.name.as_str(), add.company.as_str()), ("", "Example AB"));
    assert_eq!(add.count(), 3);

    let written = with_added(&card, &add);
    assert_eq!(written.emails.len(), 2);
    assert_eq!(written.company, "Example AB");
    assert_eq!(kept(&written, &add, Some("46")), add);
    // Undone: exactly the additions out, its own values and a later edit stay.
    let mut later = written.clone();
    later.notes = "Met at the fair".into();
    let back = without(&later, &add, Some("46"));
    assert_eq!(back.emails, card.emails);
    assert_eq!(back.phones, card.phones);
    assert_eq!((back.company.as_str(), back.notes.as_str()), ("", "Met at the fair"));
    // A company changed since is not the one added: it stays.
    later.company = "Other AB".into();
    assert_eq!(without(&later, &add, Some("46")).company, "Other AB");
}

#[test]
fn a_full_card_takes_no_more_and_the_uncapped_check_says_what_is_left() {
    let many: Vec<String> = (0..MAX_ENTRIES).map(|i| format!("a{i}@example.com")).collect();
    let card = fields("A", &many.iter().map(String::as_str).collect::<Vec<_>>(), &[], "");
    let other = fields("A", &["new@example.com"], &[], "");
    assert!(missing(&card, std::slice::from_ref(&other), None, true).is_empty());
    assert_eq!(missing(&card, &[other], None, false).emails.len(), 1);
}

// ---------------------------------------------------------------------------
// Fill in both
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fill_in_both_adds_each_books_missing_values_and_undo_takes_out_exactly_those() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();

    let (linked, rep) = f.link(&[&a.id, &g.id], &a.id, WriteKind::Fill).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert_eq!(linked.members.len(), 2);
    // The CardDAV card: Google's address, the work number and the company;
    // her mobile (written another way at Google) not twice.
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(c.contains("alice@work.example") && c.contains("+46 8 222 22 22") && c.contains("ORG:Example AB"), "{c}");
    assert_eq!(c.matches("TEL").count(), 2, "{c}");
    assert_eq!(part(&rep, &a.id).added, 3);
    // Google's person: the CardDAV address only.
    let p = f.person("g1");
    assert_eq!(values(&p, "emailAddresses"), ["alice@work.example", "alice@example.com"]);
    assert_eq!(values(&p, "phoneNumbers").len(), 2);
    assert_eq!(part(&rep, &g.id).added, 1);

    // The card is changed at its server after that: the change stays.
    {
        let mut s = dav.lock().unwrap();
        let d = s.cards["alice.vcf"].data.replace("END:VCARD", "NOTE:Met at the fair\r\nEND:VCARD");
        s.put("alice.vcf", &d);
    }
    let (undone, left) = f.undo(rep.id).await.unwrap();
    assert!(left.is_empty());
    assert!(undone.survivor.is_some());
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(!c.contains("alice@work.example") && !c.contains("222") && !c.contains("ORG"), "{c}");
    assert!(c.contains("alice@example.com") && c.contains("+46 70 111 11 11") && c.contains("NOTE:Met at the fair"), "{c}");
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@work.example"]);
    // Unlinked, and the log row undone.
    let people = f.db(people::people).await;
    assert!(people.is_empty());
    assert_eq!(f.undo(rep.id).await.err().map(|e| format!("{e:?}")), Some("Undo(Gone)".into()));
}

#[tokio::test]
async fn fill_in_both_leaves_a_read_only_book_as_it_is() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let (ro_base, ro) = dav_with(&[("alice-work.vcf", ALICE_WORK)], false).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    f.add_dav(&ro_base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();

    let (_, rep) = f.link(&[&a.id, &w.id], &a.id, WriteKind::Fill).await.unwrap();
    assert_eq!(rep.state, "done");
    assert_eq!((part(&rep, &w.id).role.as_str(), part(&rep, &w.id).why.as_str()), ("link", "read_only"));
    assert!(ro.lock().unwrap().writes.is_empty(), "nothing written to the read-only book");
    assert_eq!(card(&ro, "alice-work.vcf").unwrap(), ALICE_WORK);
    assert!(card(&dav, "alice.vcf").unwrap().contains("alice@work.example"));

    // Only read-only books: refused, nothing linked.
    let (ro2_base, _) = dav_with(&[("bob.vcf", "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:bob\r\nFN:Bob Example\r\nEMAIL:bob@example.com\r\nEND:VCARD\r\n")], false).await;
    f.add_dav(&ro2_base).await;
    let b = f.by_email("bob@example.com").await.unwrap();
    assert!(matches!(f.link(&[&w.id, &b.id], &w.id, WriteKind::Fill).await, Err(WriteError::Invalid(_))));
}

// ---------------------------------------------------------------------------
// Move into one book
// ---------------------------------------------------------------------------

#[tokio::test]
async fn move_into_google_deletes_the_carddav_card_only_after_reading_back_and_undo_puts_it_back() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();
    // The CardDAV contact is in a group, starred, and linked to a chat person.
    let aid = a.id.clone();
    f.db(move |c| {
        c.execute("INSERT INTO contact_groups (id, name) VALUES ('g-friends', 'Friends')", []).map_err(|e| e.to_string())?;
        c.execute("INSERT INTO contact_group_members (group_id, contact_id) VALUES ('g-friends', ?1)", [&aid]).map_err(|e| e.to_string())?;
        c.execute("INSERT INTO chat_contact_links (user_id, contact_id, created_at) VALUES ('@alice:example.com', ?1, 1)", [&aid]).map_err(|e| e.to_string())?;
        c.execute("UPDATE contacts SET contact_count = 9 WHERE id = ?1", [&aid]).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await;

    let (_, rep) = f.link(&[&a.id, &g.id], &g.id, WriteKind::Move).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert_eq!(part(&rep, &a.id).state, "deleted");
    assert!(card(&dav, "alice.vcf").is_none(), "deleted from the CardDAV book");
    assert!(f.by_id(&a.id).await.is_none());
    let p = f.person("g1");
    assert_eq!(values(&p, "emailAddresses"), ["alice@work.example", "alice@example.com"]);
    // Rave's side follows the contact moved into.
    let (gid, aid) = (g.id.clone(), a.id.clone());
    let (link, groups, count) = f
        .db(move |c| {
            let link: String = c.query_row("SELECT contact_id FROM chat_contact_links WHERE user_id = '@alice:example.com'", [], |r| r.get(0)).map_err(|e| e.to_string())?;
            let groups: i64 = c.query_row("SELECT COUNT(*) FROM contact_group_members WHERE contact_id = ?1", [&gid], |r| r.get(0)).map_err(|e| e.to_string())?;
            let count: i64 = c.query_row("SELECT contact_count FROM contacts WHERE id = ?1", [&gid], |r| r.get(0)).map_err(|e| e.to_string())?;
            Ok((link, groups, count))
        })
        .await;
    assert_eq!((link.as_str(), groups, count), (g.id.as_str(), 1, 9));
    // Recent merges names the deleted contact as it was.
    let recent = f.db(|c| merge::recent(c, now())).await;
    assert_eq!((recent[0].kind.as_str(), recent[0].removed[0].name.as_str()), ("move", "Alice Example"));
    // The sync-only undo refuses: the books must be changed back.
    let rid = rep.id;
    assert_eq!(f.db(move |c| Ok(merge::undo(c, rid, merge::UndoMode::Ask, now()))).await.err(), Some(UndoError::NeedsBooks));

    let (undone, _) = f.undo(rep.id).await.unwrap();
    assert!(undone.survivor.is_some());
    // The card back at its old path, as it was; the contact with its old id.
    assert_eq!(card(&dav, "alice.vcf").unwrap(), ALICE);
    let back = f.by_email("alice@example.com").await.unwrap();
    assert_eq!(back.id, aid);
    assert_eq!(back.contact_count, 9);
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@work.example"]);
    let (gid, aid2) = (g.id.clone(), a.id.clone());
    let (link, mine, theirs) = f
        .db(move |c| {
            let link: String = c.query_row("SELECT contact_id FROM chat_contact_links WHERE user_id = '@alice:example.com'", [], |r| r.get(0)).map_err(|e| e.to_string())?;
            let n = |id: &str| c.query_row("SELECT COUNT(*) FROM contact_group_members WHERE contact_id = ?1", [id], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string());
            Ok((link, n(&aid2)?, n(&gid)?))
        })
        .await;
    assert_eq!((link.as_str(), mine, theirs), (a.id.as_str(), 1, 0));
    assert!(f.db(people::people).await.is_empty());
}

#[tokio::test]
async fn move_into_carddav_and_undo_makes_the_google_person_again_under_a_new_name_with_the_old_id() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();

    let (_, rep) = f.link(&[&a.id, &g.id], &a.id, WriteKind::Move).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert!(!f.google.lock().unwrap().people.contains_key("g1"), "deleted at Google");
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(c.contains("alice@work.example") && c.contains("ORG:Example AB"), "{c}");

    f.undo(rep.id).await.unwrap();
    let people: Vec<String> = f.google.lock().unwrap().people.keys().cloned().collect();
    assert_eq!(people.len(), 1);
    assert_ne!(people[0], "g1", "Google gives the person a new resource name");
    let p = f.person(&people[0]);
    assert_eq!(values(&p, "emailAddresses"), ["alice@work.example"]);
    assert_eq!(values(&p, "phoneNumbers").len(), 2);
    // The contact in Rave is the one it was.
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, g.id);
    assert_eq!(card(&dav, "alice.vcf").unwrap().matches("EMAIL").count(), 1);
}

#[tokio::test]
async fn a_delete_that_fails_is_reported_and_finishing_adds_nothing_twice() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();
    // The server refuses changes from now on (it said writable at the sync).
    dav.lock().unwrap().writable = false;

    let (_, rep) = f.link(&[&a.id, &g.id], &g.id, WriteKind::Move).await.unwrap();
    assert_eq!(rep.state, "partial");
    assert!(!part(&rep, &a.id).error.is_empty(), "{rep:?}");
    assert_eq!(part(&rep, &a.id).state, "deleting");
    assert!(card(&dav, "alice.vcf").is_some());
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@work.example", "alice@example.com"]);
    let patches = f.google.lock().unwrap().calls_of("PATCH").len();
    // Still linked meanwhile.
    assert_eq!(f.db(people::people).await.len(), 2);

    dav.lock().unwrap().writable = true;
    let done = finish(&f.books(), &f.pool, USER, rep.id, now()).await.unwrap();
    assert_eq!(done.state, "done", "{done:?}");
    assert!(card(&dav, "alice.vcf").is_none());
    assert_eq!(f.google.lock().unwrap().calls_of("PATCH").len(), patches, "nothing written twice");
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@work.example", "alice@example.com"]);
    assert_eq!(finish(&f.books(), &f.pool, USER, rep.id, now()).await.err(), Some(WriteError::Gone));
}

#[tokio::test]
async fn a_card_changed_at_its_server_right_before_the_delete_is_not_deleted() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();
    // Someone adds a note at the CardDAV server between Rave's read and its DELETE.
    let changed = ALICE.replace("END:VCARD", "NOTE:Call after five\r\nEND:VCARD");
    dav.lock().unwrap().change_before_delete = Some(changed.clone());

    let (_, rep) = f.link(&[&a.id, &g.id], &g.id, WriteKind::Move).await.unwrap();
    assert_eq!(rep.state, "partial", "{rep:?}");
    assert_eq!((part(&rep, &a.id).state.as_str(), part(&rep, &a.id).error.as_str()), ("deleting", "conflict"));
    // One DELETE with the etag read, not tried again with the newer one.
    assert_eq!(dav.lock().unwrap().writes.iter().filter(|w| w.0 == "DELETE").count(), 1);
    assert_eq!(card(&dav, "alice.vcf").unwrap(), changed);
    assert!(f.by_id(&a.id).await.is_some());
}

#[tokio::test]
async fn a_delete_made_whose_answer_was_lost_is_known_as_deleted_and_put_back_by_undo() {
    for finish_first in [true, false] {
        let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
        let f = Fx::new(&[("g1", alice_at_google())]).await;
        f.add_dav(&base).await;
        f.google_on().await;
        let a = f.by_email("alice@example.com").await.unwrap();
        let g = f.by_email("alice@work.example").await.unwrap();
        // The server deletes the card but its answer is an error.
        dav.lock().unwrap().fail_after_delete = true;

        let (_, rep) = f.link(&[&a.id, &g.id], &g.id, WriteKind::Move).await.unwrap();
        assert_eq!(rep.state, "partial", "{rep:?}");
        assert_eq!(part(&rep, &a.id).state, "deleting");
        assert!(!part(&rep, &a.id).error.is_empty());
        assert!(card(&dav, "alice.vcf").is_none(), "deleted at the server all the same");
        dav.lock().unwrap().fail_after_delete = false;

        if finish_first {
            // Finishing finds it gone: deleted by the move, not by someone else.
            let done = finish(&f.books(), &f.pool, USER, rep.id, now()).await.unwrap();
            assert_eq!((done.state.as_str(), part(&done, &a.id).state.as_str()), ("done", "deleted"), "{done:?}");
        }
        f.undo(rep.id).await.unwrap();
        assert_eq!(card(&dav, "alice.vcf").unwrap(), ALICE, "put back (finished first: {finish_first})");
        assert_eq!(f.by_email("alice@example.com").await.unwrap().id, a.id);
        assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@work.example"]);
    }
}

#[tokio::test]
async fn undo_of_a_refused_delete_gives_the_chat_people_back_and_a_deleted_part_without_its_book_is_an_error() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();
    let aid = a.id.clone();
    f.db(move |c| {
        c.execute("INSERT INTO chat_contact_links (user_id, contact_id, created_at) VALUES ('@alice:example.com', ?1, 1)", [&aid]).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await;
    dav.lock().unwrap().refuse_delete = true;
    let (_, rep) = f.link(&[&a.id, &g.id], &g.id, WriteKind::Move).await.unwrap();
    assert_eq!(part(&rep, &a.id).state, "deleting");
    assert!(card(&dav, "alice.vcf").is_some());
    let link = || f.db(|c| c.query_row("SELECT contact_id FROM chat_contact_links WHERE user_id = '@alice:example.com'", [], |r| r.get::<_, String>(0)).map_err(|e| e.to_string()));
    assert_eq!(link().await, g.id);

    // A record whose deleted part lost its book is not undone as if all were back.
    let rid = rep.id;
    let saved = f.db(move |c| c.query_row("SELECT after FROM contact_merges WHERE id = ?1", [rid], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())).await;
    let broken = {
        let mut rec = record_of(&saved).unwrap();
        let n = rec.parts.iter().position(|p| p.role == "move").unwrap();
        (rec.parts[n].state, rec.parts[n].book) = ("deleted".into(), None);
        rec
    };
    f.db(move |c| store(c, rid, &broken)).await;
    assert!(matches!(f.undo(rep.id).await, Err(UndoFail::Partial(_))));
    let back = record_of(&saved).unwrap();
    f.db(move |c| store(c, rid, &back)).await;

    f.undo(rep.id).await.unwrap();
    assert_eq!(link().await, a.id, "the chat person is the card's again");
    assert_eq!(card(&dav, "alice.vcf").unwrap(), ALICE);
}

#[tokio::test]
async fn an_undo_that_stopped_half_way_keeps_its_row_and_cards_past_the_undo_window() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let f = Fx::new(&[("g1", alice_at_google())]).await;
    f.add_dav(&base).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let g = f.by_email("alice@work.example").await.unwrap();
    let (_, rep) = f.link(&[&a.id, &g.id], &g.id, WriteKind::Move).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");

    // The undo takes the additions out, then cannot put the card back.
    dav.lock().unwrap().writable = false;
    assert!(matches!(f.undo(rep.id).await, Err(UndoFail::Partial(_))));
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@work.example"]);
    assert!(card(&dav, "alice.vcf").is_none());
    // Finishing the move again is refused: the undo is to be finished.
    assert!(matches!(finish(&f.books(), &f.pool, USER, rep.id, now()).await, Err(WriteError::Invalid(_))));

    // 31 days later, after the log was pruned: the row and its card are still there.
    let later = now() + 31 * 86_400;
    f.db(move |c| merge::prune_log(c, later)).await;
    let listed = f.db(move |c| merge::recent(c, later)).await;
    let row = listed.iter().find(|m| m.id == rep.id).expect("listed while its undo is unfinished");
    assert!(row.write.as_ref().is_some_and(|w| w.undoing));
    dav.lock().unwrap().writable = true;
    undo(&f.books(), &f.pool, USER, rep.id, later).await.unwrap();
    assert_eq!(card(&dav, "alice.vcf").unwrap(), ALICE);
    assert_eq!(f.by_email("alice@example.com").await.unwrap().id, a.id);
}

#[tokio::test]
async fn read_only_books_are_never_moved_out_of_or_into_and_carddav_to_carddav_moves() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE)], true).await;
    let (other_base, other) = dav_with(&[("alice-work.vcf", ALICE_WORK)], true).await;
    let (ro_base, ro) = dav_with(&[("alice-ro.vcf", "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:alice-ro\r\nFN:Alice Example\r\nEMAIL:alice@club.example\r\nEND:VCARD\r\n")], false).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    f.add_dav(&other_base).await;
    f.add_dav(&ro_base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let r = f.by_email("alice@club.example").await.unwrap();

    // Into a read-only book: refused before anything is written or linked.
    assert!(matches!(f.link(&[&a.id, &r.id], &r.id, WriteKind::Move).await, Err(WriteError::Invalid(_))));
    assert!(f.db(people::people).await.is_empty());

    let (_, rep) = f.link(&[&a.id, &w.id, &r.id], &a.id, WriteKind::Move).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    // The read-only one stays, linked.
    assert_eq!((part(&rep, &r.id).role.as_str(), part(&rep, &r.id).why.as_str()), ("link", "read_only"));
    assert!(ro.lock().unwrap().writes.is_empty());
    assert!(f.by_id(&r.id).await.is_some());
    // The other CardDAV account's card moved in, then deleted there.
    assert!(card(&other, "alice-work.vcf").is_none());
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(c.contains("alice@work.example") && c.contains("+46 8 222 22 22") && c.contains("ORG:Example AB"), "{c}");
    // A read-only book's contact is not moved: its values stay where they are.
    assert!(!c.contains("alice@club.example"), "{c}");

    f.undo(rep.id).await.unwrap();
    assert_eq!(card(&other, "alice-work.vcf").unwrap(), ALICE_WORK);
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(!c.contains("work.example") && !c.contains("ORG"), "{c}");
}

#[test]
fn kinds_of_added_entries_are_kept() {
    let card = fields("A", &["a@example.com"], &[], "");
    let mut other = fields("A", &[], &[], "");
    other.phones = vec![Entry { value: "+46 8 1234 5678".into(), kind: Kind::of(&["work"]) }];
    assert_eq!(missing(&card, &[other], None, true).phones[0].kind, Kind::of(&["work"]));
}
