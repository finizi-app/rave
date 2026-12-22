//! Merging contacts of one address book there, against the in-process fakes
//! of Google's People API and a CardDAV server (the fixture of
//! [`super::super::tests`]): the write and the delete, refusals that change
//! nothing, a delete refused after the write and finished later, chat
//! people, groups and stars following the contact that stays, and undo.

use serde_json::json;

use super::super::tests::{alice_at_google, card, dav_with, now, values, Fx, USER};
use super::*;
use crate::contacts::merge::recent;

const STARRED: &str = "contactGroups/starred";

fn alice_home() -> Value {
    json!({
        "names": [{ "displayName": "Alice Example", "givenName": "Alice", "familyName": "Example", "metadata": { "primary": true } }],
        "emailAddresses": [{ "value": "alice@example.com", "type": "home" }],
        "phoneNumbers": [{ "value": "+46 70 111 11 11", "type": "mobile" }]
    })
}

fn starred(mut p: Value) -> Value {
    p["memberships"] = json!([{ "contactGroupMembership": { "contactGroupId": "starred", "contactGroupResourceName": STARRED } }]);
    p
}

fn is_starred(p: &Value) -> bool {
    p["memberships"].as_array().is_some_and(|a| a.iter().any(|m| m["contactGroupMembership"]["contactGroupResourceName"] == STARRED))
}

fn entries(v: &[&str]) -> Vec<Entry> {
    v.iter().map(|e| Entry::from(*e)).collect()
}

/// Both Alices as one: both addresses, both numbers, the company.
fn both(name: &str) -> MergeFields {
    MergeFields {
        name: name.into(),
        emails: entries(&["alice@example.com", "alice@work.example"]),
        phones: entries(&["+46 70 111 11 11", "+46 8 222 22 22"]),
        company: "Example AB".into(),
        ..MergeFields::default()
    }
}

impl Fx {
    async fn token(&self, ids: &[&str]) -> String {
        let lookup: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        self.db(move |c| {
            let mut all = Vec::new();
            for id in &lookup {
                all.push(db::contacts::get_contact(c, id)?.unwrap());
            }
            Ok(duplicates::token(&all))
        })
        .await
    }

    async fn merge_in_book(&self, ids: &[&str], survivor: &str, fields: Option<MergeFields>) -> Result<(Merged, Report), MergeError> {
        let input = MergeInput { members: ids.iter().map(|s| s.to_string()).collect(), survivor: survivor.into(), token: self.token(ids).await, fields };
        merge(&self.books(), &self.pool, USER, input, now()).await
    }

    async fn undo_in_book(&self, id: i64, mode: UndoMode) -> Result<Undone, UndoFail> {
        undo(&self.books(), &self.pool, USER, id, mode, now()).await
    }

    async fn sql_text(&self, q: &'static str, arg: String) -> Option<String> {
        self.db(move |c| c.query_row(q, [&arg], |r| r.get(0)).optional().map_err(|e| e.to_string())).await
    }

    async fn merges(&self) -> Vec<merge::MergeView> {
        self.db(|c| recent(c, now())).await
    }
}

fn part<'a>(r: &'a Report, id: &str) -> &'a super::super::PartView {
    r.parts.iter().find(|p| p.id == id).unwrap()
}

// ---------------------------------------------------------------------------
// Google
// ---------------------------------------------------------------------------

#[tokio::test]
async fn google_merge_updates_the_one_that_stays_deletes_the_other_and_undo_makes_it_again() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", starred(alice_at_google()))]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    assert_eq!(a.book_id, w.book_id);
    assert!(w.is_favorite && !a.is_favorite);
    // The other is in a group and linked to a chat person.
    let wid = w.id.clone();
    f.db(move |c| {
        c.execute("INSERT INTO contact_groups (id, name) VALUES ('g-friends', 'Friends')", []).map_err(|e| e.to_string())?;
        c.execute("INSERT INTO contact_group_members (group_id, contact_id) VALUES ('g-friends', ?1)", [&wid]).map_err(|e| e.to_string())?;
        c.execute("INSERT INTO chat_contact_links (user_id, contact_id, created_at) VALUES ('@alice:example.com', ?1, 1)", [&wid]).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await;

    // Duplicates offers the merge inside the book.
    let view = f.db(duplicates::view).await;
    let g = view.groups.iter().find(|g| g.members.iter().any(|m| m.id == a.id)).expect("a group");
    assert!(g.in_book && g.mergeable && g.blocked.is_none(), "{g:?}");

    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert_eq!(done.removed, std::slice::from_ref(&w.id));
    assert_eq!(part(&rep, &w.id).state, "deleted");
    // Google: the one that stays updated with its etag, the other deleted.
    let p = f.person("g1");
    assert_eq!(values(&p, "emailAddresses"), ["alice@example.com", "alice@work.example"]);
    assert_eq!(values(&p, "phoneNumbers").len(), 2);
    assert_eq!(p["organizations"][0]["name"], "Example AB");
    assert!(!f.google.lock().unwrap().people.contains_key("g2"));
    let patch = f.google.lock().unwrap().calls_of("PATCH")[0].2.clone();
    assert!(patch["etag"].is_string(), "sent with the etag: {patch}");
    // The star follows to Google; Rave's side follows the contact that stays.
    assert!(is_starred(&f.person("g1")));
    assert!(f.by_id(&w.id).await.is_none());
    let link = f.sql_text("SELECT contact_id FROM chat_contact_links WHERE user_id = ?1", "@alice:example.com".into()).await;
    assert_eq!(link.as_deref(), Some(a.id.as_str()));
    let group = f.sql_text("SELECT group_id FROM contact_group_members WHERE contact_id = ?1", a.id.clone()).await;
    assert_eq!(group.as_deref(), Some("g-friends"));
    let merges = f.merges().await;
    assert_eq!((merges[0].kind.as_str(), merges[0].state.as_str(), merges[0].can_undo), ("merge", "done", true));
    assert_eq!(merges[0].write.as_ref().map(|w| w.kind), Some(WriteKind::Merge));
    // The removed contact names the one it went into (chat names follow it).
    let wid = w.id.clone();
    assert_eq!(f.db(move |c| merge::merged_into(c, &wid)).await.as_deref(), Some(a.id.as_str()));

    let undone = f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(undone.restored, std::slice::from_ref(&w.id));
    // The one that stays as it was at Google, unstarred.
    let p = f.person("g1");
    assert_eq!(values(&p, "emailAddresses"), ["alice@example.com"]);
    assert_eq!(values(&p, "phoneNumbers"), ["+46 70 111 11 11"]);
    assert!(p.get("organizations").is_none() && !is_starred(&p), "{p}");
    // The other made again (a new resource name), with its old id in Rave.
    let again: Vec<String> = f.google.lock().unwrap().people.keys().filter(|k| *k != "g1").cloned().collect();
    assert_eq!(again.len(), 1);
    assert_ne!(again[0], "g2");
    assert_eq!(values(&f.person(&again[0]), "emailAddresses"), ["alice@work.example"]);
    assert!(is_starred(&f.person(&again[0])));
    let back = f.by_email("alice@work.example").await.unwrap();
    assert_eq!(back.id, w.id);
    let link = f.sql_text("SELECT contact_id FROM chat_contact_links WHERE user_id = ?1", "@alice:example.com".into()).await;
    assert_eq!(link.as_deref(), Some(w.id.as_str()));
    let groups = f.sql_text("SELECT group_concat(contact_id) FROM contact_group_members WHERE group_id = ?1", "g-friends".into()).await;
    assert_eq!(groups.as_deref(), Some(w.id.as_str()));
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Undo(UndoError::Gone))));
}

#[tokio::test]
async fn a_stale_etag_or_no_permission_deletes_nothing_and_logs_nothing() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();

    // Google keeps refusing the etag (the person changes there all the time).
    f.google.lock().unwrap().refuse_update = Some("Request person.etag is different than the current person.etag. Clear local cache and get the latest person.".into());
    let r = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await;
    assert_eq!(r.err(), Some(MergeError::Write("conflict".into())));
    // No permission to change it.
    f.google.lock().unwrap().refuse_update = Some("Contact is read-only.".into());
    let r = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await;
    assert!(matches!(r, Err(MergeError::Write(ref why)) if !why.is_empty() && why != "conflict"), "{r:?}");
    f.google.lock().unwrap().refuse_update = None;

    assert!(f.google.lock().unwrap().calls_of("DELETE").is_empty(), "nothing deleted");
    assert!(f.google.lock().unwrap().people.contains_key("g2"));
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@example.com"]);
    assert!(f.by_id(&w.id).await.is_some());
    assert!(f.merges().await.is_empty(), "nothing to undo: not logged");

    // Changed at Google since it was shown: reviewed again, nothing written.
    let patches = f.google.lock().unwrap().calls_of("PATCH").len();
    {
        let mut m = f.google.lock().unwrap();
        let mut p = m.person("g2");
        p["biographies"] = json!([{ "value": "Met at the fair" }]);
        m.put("g2", p);
    }
    let r = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await;
    assert_eq!(r.err(), Some(MergeError::Stale));
    assert_eq!(f.google.lock().unwrap().calls_of("PATCH").len(), patches);
}

#[tokio::test]
async fn a_delete_refused_after_the_write_is_partial_finish_goes_on_and_undo_takes_it_back() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    f.google.lock().unwrap().refuse_delete = true;

    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "partial", "{rep:?}");
    assert!(!part(&rep, &w.id).error.is_empty());
    assert_eq!(part(&rep, &w.id).state, "deleting");
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@example.com", "alice@work.example"]);
    assert!(f.google.lock().unwrap().people.contains_key("g2"));
    let m = &f.merges().await[0];
    assert_eq!((m.state.as_str(), m.can_undo), ("partial", true));

    f.google.lock().unwrap().refuse_delete = false;
    let patches = f.google.lock().unwrap().calls_of("PATCH").len();
    let fin = super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await.unwrap();
    assert_eq!(fin.state, "done", "{fin:?}");
    assert!(!f.google.lock().unwrap().people.contains_key("g2"));
    assert_eq!(f.google.lock().unwrap().calls_of("PATCH").len(), patches, "the one that stays not written twice");

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@example.com"]);
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

#[tokio::test]
async fn a_card_changed_at_google_before_finish_is_not_deleted() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    f.google.lock().unwrap().refuse_delete = true;
    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "partial");
    // A number added to the other at Google after the merge: not in the merged card.
    {
        let mut m = f.google.lock().unwrap();
        m.refuse_delete = false;
        let mut p = m.person("g2");
        p["phoneNumbers"] = json!([{ "value": "+46 8 222 22 22", "type": "work" }, { "value": "+46 31 333 33 33" }]);
        m.put("g2", p);
    }
    let fin = super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await.unwrap();
    assert_eq!(fin.state, "partial", "{fin:?}");
    assert_eq!(part(&fin, &w.id).error, "changed");
    assert!(f.google.lock().unwrap().people.contains_key("g2"), "not deleted");
    assert_eq!(f.google.lock().unwrap().calls_of("DELETE").len(), 1, "only the refused one");

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@example.com"]);
    assert_eq!(values(&f.person("g2"), "phoneNumbers").len(), 2, "its change kept");
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

#[tokio::test]
async fn a_google_delete_made_whose_answer_was_lost_is_put_back_by_undo() {
    for finish_first in [true, false] {
        let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
        f.google_on().await;
        let a = f.by_email("alice@example.com").await.unwrap();
        let w = f.by_email("alice@work.example").await.unwrap();
        f.google.lock().unwrap().fail_after_delete = true;
        let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
        assert_eq!((rep.state.as_str(), part(&rep, &w.id).state.as_str()), ("partial", "deleting"), "{rep:?}");
        assert!(!f.google.lock().unwrap().people.contains_key("g2"), "deleted at Google all the same");
        f.google.lock().unwrap().fail_after_delete = false;
        if finish_first {
            let fin = super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await.unwrap();
            assert_eq!((fin.state.as_str(), part(&fin, &w.id).state.as_str()), ("done", "deleted"), "{fin:?}");
        }
        let undone = f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
        assert_eq!(undone.restored, std::slice::from_ref(&w.id));
        assert_eq!(f.google.lock().unwrap().people.len(), 2, "made again (finished first: {finish_first})");
        assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
    }
}

#[tokio::test]
async fn a_write_google_merged_with_its_own_change_is_not_written_again_and_undo_asks() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    // The name is changed at Google just as Rave writes another one: Google's
    // name is kept, the rest written, and the update ends in a conflict.
    f.google.lock().unwrap().change_before_update = Some(json!({ "names": [{ "displayName": "Alice Q. Example", "givenName": "Alice Q.", "familyName": "Example" }] }));
    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice M. Example"))).await.unwrap();
    assert_eq!(rep.state, "partial", "{rep:?}");
    assert_eq!(part(&rep, &a.id).error, "conflict");
    assert!(f.google.lock().unwrap().people.contains_key("g2"), "nothing deleted");
    let p = f.person("g1");
    assert_eq!(values(&p, "emailAddresses"), ["alice@example.com", "alice@work.example"], "written");
    assert_eq!(p["names"][0]["displayName"], "Alice Q. Example");

    // Finishing does not write the merged card over Google's change.
    let patches = f.google.lock().unwrap().calls_of("PATCH").len();
    let fin = super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await.unwrap();
    assert_eq!(part(&fin, &a.id).error, "changed", "{fin:?}");
    assert_eq!(f.google.lock().unwrap().calls_of("PATCH").len(), patches);
    // Undo asks first: the card is not only this merge's write.
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Undo(UndoError::Changed))));
    assert_eq!(f.google.lock().unwrap().calls_of("PATCH").len(), patches);
    f.undo_in_book(done.id, UndoMode::Keep).await.unwrap();
    let p = f.person("g1");
    assert_eq!(values(&p, "emailAddresses"), ["alice@example.com"]);
    assert_eq!(p["names"][0]["displayName"], "Alice Q. Example", "kept");
}

#[tokio::test]
async fn an_undo_that_stopped_half_way_can_be_finished_after_the_undo_window() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let (done, _) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();

    // The one that stays is changed back, then Google refuses to make the other again.
    f.google.lock().unwrap().refuse_create = true;
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Partial(_))));
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@example.com"]);
    assert_eq!(f.google.lock().unwrap().people.len(), 1);
    // Finishing the merge is refused while its undo is half-way.
    let fin = super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await;
    assert!(matches!(fin, Err(super::super::WriteError::Invalid(_))), "{fin:?}");
    assert_eq!(f.google.lock().unwrap().people.len(), 1);

    let later = now() + 31 * 86_400;
    f.db(move |c| merge::prune_log(c, later)).await;
    let listed = f.db(move |c| recent(c, later)).await;
    let row = listed.iter().find(|m| m.id == done.id).expect("still listed");
    assert!(row.can_undo && row.write.as_ref().is_some_and(|w| w.undoing), "{row:?}");
    f.google.lock().unwrap().refuse_create = false;
    undo(&f.books(), &f.pool, USER, done.id, UndoMode::Ask, later).await.unwrap();
    assert_eq!(f.google.lock().unwrap().people.len(), 2);
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

#[tokio::test]
async fn undo_asks_about_a_change_since_and_keeps_it_without_what_the_other_brought() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let (done, _) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    // Changed at Google after the merge.
    {
        let mut m = f.google.lock().unwrap();
        let mut p = m.person("g1");
        p["biographies"] = json!([{ "value": "Met at the fair" }]);
        m.put("g1", p);
    }
    let patches = f.google.lock().unwrap().calls_of("PATCH").len();
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Undo(UndoError::Changed))));
    assert_eq!(f.google.lock().unwrap().calls_of("PATCH").len(), patches, "nothing written before the user chooses");
    assert!(f.google.lock().unwrap().calls_of("POST").iter().all(|c| !c.0.contains("createContact")));

    f.undo_in_book(done.id, UndoMode::Keep).await.unwrap();
    let p = f.person("g1");
    // The note made since stays; what the other brought goes back to it.
    assert_eq!(p["biographies"][0]["value"], "Met at the fair");
    assert_eq!(values(&p, "emailAddresses"), ["alice@example.com"]);
    assert_eq!(values(&p, "phoneNumbers"), ["+46 70 111 11 11"]);
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

#[tokio::test]
async fn duplicates_sharing_an_address_come_back_on_undo() {
    // One person entered twice: the same address, the second also with one of its own and a number.
    let mut twin = alice_home();
    twin["emailAddresses"] = json!([{ "value": "alice@example.com" }, { "value": "alice@home.example" }]);
    twin["phoneNumbers"] = json!([{ "value": "+46 8 222 22 22", "type": "work" }]);
    let f = Fx::new(&[("g1", alice_home()), ("g2", twin)]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let t = f.by_email("alice@home.example").await.unwrap();
    assert_ne!(a.id, t.id);
    assert_eq!(a.book_id, t.book_id);

    let mut fields = both("Alice Example");
    fields.emails = entries(&["alice@example.com", "alice@home.example"]);
    fields.company = String::new();
    let (done, rep) = f.merge_in_book(&[&a.id, &t.id], &a.id, Some(fields)).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert_eq!(f.google.lock().unwrap().people.len(), 1);
    assert_eq!(values(&f.person("g1"), "phoneNumbers").len(), 2);

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(f.google.lock().unwrap().people.len(), 2, "made again, sharing the address");
    assert_eq!(values(&f.person("g1"), "emailAddresses"), ["alice@example.com"]);
    assert_eq!(values(&f.person("g1"), "phoneNumbers"), ["+46 70 111 11 11"]);
    let back = f.by_email("alice@home.example").await.unwrap();
    assert_eq!(back.id, t.id);
}

#[tokio::test]
async fn what_rave_does_not_read_of_a_google_duplicate_goes_to_the_one_that_stays_and_back_on_undo() {
    let mut other = alice_at_google();
    // The second one comes from her Google profile: not the contact's own.
    other["urls"] = json!([
        { "value": "https://alice.example", "type": "homePage", "formattedType": "Home Page" },
        { "value": "https://profile.example/alice", "metadata": { "source": { "type": "PROFILE", "id": "1" } } }
    ]);
    other["nicknames"] = json!([{ "value": "Ali" }]);
    other["relations"] = json!([{ "person": "Bob Example", "type": "spouse" }]);
    other["userDefined"] = json!([{ "key": "Locker", "value": "12" }]);
    other["occupations"] = json!([{ "value": "Engineer" }]);
    other["memberships"] = json!([{ "contactGroupMembership": { "contactGroupId": "friends", "contactGroupResourceName": "contactGroups/friends" } }]);
    let mut stays = alice_home();
    stays["urls"] = json!([{ "value": "https://blog.example" }, { "value": "https://profile.example/a", "metadata": { "source": { "type": "PROFILE", "id": "2" } } }]);
    let f = Fx::new(&[("g1", stays), ("g2", other)]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();

    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert!(!f.google.lock().unwrap().people.contains_key("g2"));
    // Written with the contact's own entries only (the mock keeps what is sent).
    let p = f.person("g1");
    assert_eq!(values(&p, "urls"), ["https://blog.example", "https://alice.example"]);
    assert_eq!(values(&p, "nicknames"), ["Ali"]);
    assert_eq!(p["relations"][0]["person"], "Bob Example");
    assert_eq!(p["userDefined"][0]["value"], "12");
    assert_eq!(values(&p, "occupations"), ["Engineer"]);
    assert!(p["memberships"].as_array().unwrap().iter().any(|m| m["contactGroupMembership"]["contactGroupResourceName"] == "contactGroups/friends"), "{p}");

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    let p = f.person("g1");
    assert_eq!(values(&p, "urls"), ["https://blog.example"]);
    assert!(p.get("nicknames").is_none() && p.get("relations").is_none() && p.get("userDefined").is_none() && p.get("occupations").is_none(), "{p}");
    assert!(p["memberships"].as_array().is_none_or(|a| a.iter().all(|m| m["contactGroupMembership"]["contactGroupResourceName"] != "contactGroups/friends")), "{p}");
    // The other made again whole: what Rave does not read, its label too.
    let again: Vec<String> = f.google.lock().unwrap().people.keys().filter(|k| *k != "g1").cloned().collect();
    let q = f.person(&again[0]);
    assert_eq!(values(&q, "urls"), ["https://alice.example"], "not the profile's");
    assert_eq!(values(&q, "nicknames"), ["Ali"]);
    assert_eq!(q["relations"][0]["type"], "spouse");
    assert_eq!(values(&q, "occupations"), ["Engineer"]);
    assert!(q["memberships"].as_array().unwrap().iter().any(|m| m["contactGroupMembership"]["contactGroupResourceName"] == "contactGroups/friends"), "{q}");
    let made = f.google.lock().unwrap().calls_of("POST").into_iter().find(|c| c.0.contains("createContact")).unwrap().2;
    assert!(made.get("metadata").is_none() && made["urls"][0].get("formattedType").is_none(), "made without what Google makes: {made}");
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

#[tokio::test]
async fn an_undo_whose_create_answer_was_lost_does_not_make_the_person_twice() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let (done, _) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();

    // Google makes the person but its answer is lost.
    f.google.lock().unwrap().fail_after_create = true;
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Partial(_))));
    assert_eq!(f.google.lock().unwrap().people.len(), 2, "made all the same");
    f.google.lock().unwrap().fail_after_create = false;

    let undone = f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(undone.restored, std::slice::from_ref(&w.id));
    assert_eq!(f.google.lock().unwrap().people.len(), 2, "the one made before is found, not made again");
    assert_eq!(f.google.lock().unwrap().calls_of("POST").iter().filter(|c| c.0.contains("createContact")).count(), 1);
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

#[tokio::test]
async fn a_carry_that_stops_half_way_is_finished_without_doubles_and_undone_in_full() {
    let mut other = alice_at_google();
    other["urls"] = json!([{ "value": "https://alice.example" }]);
    other["memberships"] = json!([{ "contactGroupMembership": { "contactGroupId": "friends", "contactGroupResourceName": "contactGroups/friends" } }]);
    let f = Fx::new(&[("g1", alice_home()), ("g2", other)]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    // The websites are written, then the label is refused.
    f.google.lock().unwrap().refuse_labels = true;
    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "partial", "{rep:?}");
    assert!(f.google.lock().unwrap().people.contains_key("g2"), "not deleted");
    assert_eq!(values(&f.person("g1"), "urls"), ["https://alice.example"]);

    f.google.lock().unwrap().refuse_labels = false;
    let fin = super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await.unwrap();
    assert_eq!(fin.state, "done", "{fin:?}");
    let p = f.person("g1");
    assert_eq!(values(&p, "urls"), ["https://alice.example"], "not twice");
    assert!(p["memberships"].as_array().unwrap().iter().any(|m| m["contactGroupMembership"]["contactGroupResourceName"] == "contactGroups/friends"));

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    let p = f.person("g1");
    assert!(p.get("urls").is_none(), "all of the plan taken out: {p}");
    assert!(p["memberships"].as_array().is_none_or(|a| a.iter().all(|m| m["contactGroupMembership"]["contactGroupResourceName"] != "contactGroups/friends")));
}

#[tokio::test]
async fn an_undo_that_cannot_finish_can_be_given_up() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let (done, _) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    // Not to be given up while no undo is under way.
    assert!(matches!(super::super::abandon(&f.pool, USER, done.id).await, Err(super::super::WriteError::NotFound | super::super::WriteError::Invalid(_))));

    f.google.lock().unwrap().refuse_create = true;
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Partial(_))));
    super::super::abandon(&f.pool, USER, done.id).await.unwrap();
    let row = f.merges().await.into_iter().find(|m| m.id == done.id).unwrap();
    assert_eq!((row.state.as_str(), row.can_undo), ("abandoned", false));
    assert!(!row.write.as_ref().unwrap().undoing);
    let did = done.id;
    let after = f.db(move |c| c.query_row("SELECT after FROM contact_merges WHERE id = ?1", [did], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())).await;
    assert!(!after.contains("BEGIN:VCARD") && !after.contains("\"person\""), "the kept cards are forgotten: {after}");
    f.google.lock().unwrap().refuse_create = false;
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Undo(UndoError::Gone))));
    assert!(super::super::finish(&f.books(), &f.pool, USER, done.id, now()).await.is_err());
}

#[tokio::test]
async fn a_person_made_again_that_google_does_not_list_yet_is_waited_for() {
    let f = Fx::new(&[("g1", alice_home()), ("g2", alice_at_google())]).await;
    f.google_on().await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let (done, _) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    f.google.lock().unwrap().fail_after_create = true;
    assert!(matches!(f.undo_in_book(done.id, UndoMode::Ask).await, Err(UndoFail::Partial(_))));
    // Google lists it only from the third listing on.
    {
        let mut m = f.google.lock().unwrap();
        m.fail_after_create = false;
        m.list_lag = 2;
    }
    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(f.google.lock().unwrap().people.len(), 2, "not made twice");
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
}

// ---------------------------------------------------------------------------
// CardDAV
// ---------------------------------------------------------------------------

const ALICE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:alice\r\nFN:Alice Example\r\nN:Example;Alice;;;\r\n\
EMAIL;TYPE=INTERNET:alice@example.com\r\nTEL;TYPE=CELL:+46 70 111 11 11\r\nEND:VCARD\r\n";
const ALICE_WORK: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:alice-work\r\nFN:Alice Example\r\nN:Example;Alice;;;\r\n\
EMAIL;TYPE=INTERNET;TYPE=WORK:alice@work.example\r\nTEL;TYPE=WORK:+46 8 222 22 22\r\nORG:Example AB\r\nEND:VCARD\r\n";

#[tokio::test]
async fn carddav_merge_puts_with_if_match_deletes_and_undo_puts_both_back_as_they_were() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE), ("alice-work.vcf", ALICE_WORK)], true).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    // A contact of Rave's own in the group too: folded into the card.
    f.db(|c| {
        let own = Contact { id: "own-alice".into(), name: "Alice Example".into(), email: "alice@home.example".into(), ..Contact::default() };
        db::contacts::upsert_contact(c, &own)?;
        c.execute("INSERT INTO chat_contact_links (user_id, contact_id, created_at) VALUES ('@alice:example.com', 'own-alice', 1)", []).map_err(|e| e.to_string())?;
        Ok(())
    })
    .await;
    let mut fields = both("Alice Example");
    fields.emails.push(Entry::from("alice@home.example"));

    let (done, rep) = f.merge_in_book(&[&a.id, &w.id, "own-alice"], &a.id, Some(fields)).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(c.contains("alice@work.example") && c.contains("alice@home.example") && c.contains("ORG:Example AB"), "{c}");
    assert!(card(&dav, "alice-work.vcf").is_none());
    let writes = dav.lock().unwrap().writes.clone();
    assert!(writes.iter().any(|w| w.0 == "PUT" && w.1 == "alice.vcf" && w.2.is_some()), "PUT with If-Match: {writes:?}");
    assert!(writes.iter().any(|w| w.0 == "DELETE" && w.1 == "alice-work.vcf" && w.2.is_some()), "DELETE with If-Match: {writes:?}");
    assert!(f.by_id("own-alice").await.is_none());
    let link = f.sql_text("SELECT contact_id FROM chat_contact_links WHERE user_id = ?1", "@alice:example.com".into()).await;
    assert_eq!(link.as_deref(), Some(a.id.as_str()));

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(card(&dav, "alice-work.vcf").unwrap(), ALICE_WORK);
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(!c.contains("work.example") && !c.contains("home.example") && !c.contains("ORG"), "{c}");
    assert_eq!(f.by_email("alice@work.example").await.unwrap().id, w.id);
    assert_eq!(f.by_email("alice@home.example").await.unwrap().id, "own-alice");
    let link = f.sql_text("SELECT contact_id FROM chat_contact_links WHERE user_id = ?1", "@alice:example.com".into()).await;
    assert_eq!(link.as_deref(), Some("own-alice"));
}

#[tokio::test]
async fn a_read_only_carddav_book_stays_blocked_and_nothing_is_written() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE), ("alice-work.vcf", ALICE_WORK)], false).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();

    let view = f.db(duplicates::view).await;
    let g = view.groups.iter().find(|g| g.members.iter().any(|m| m.id == a.id)).expect("a group");
    assert!(!g.in_book && !g.mergeable && g.blocked == Some("read_only"), "{g:?}");
    let (aid, wid) = (a.id.clone(), w.id.clone());
    let preview = f.db(move |c| duplicates::preview(c, &aid, &wid)).await.unwrap();
    assert_eq!(preview.blocked, Some("read_only"));

    assert_eq!(f.merge_in_book(&[&a.id, &w.id], &a.id, None).await.err(), Some(MergeError::ReadOnly));
    assert!(dav.lock().unwrap().writes.is_empty());
    // A merge of Rave's own refuses them as before.
    let input = MergeInput { members: vec![a.id.clone(), w.id.clone()], survivor: a.id.clone(), token: f.token(&[&a.id, &w.id]).await, fields: None };
    assert_eq!(f.db(move |c| Ok(merge::merge(c, &input, None, now(), false))).await.err(), Some(MergeError::NotOwn));
}

#[tokio::test]
async fn a_carddav_delete_refused_leaves_the_other_card_and_its_chat_people_go_back_on_undo() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE), ("alice-work.vcf", ALICE_WORK)], true).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    // The one to be deleted is linked to a chat person.
    let aid = a.id.clone();
    f.db(move |c| {
        c.execute("INSERT INTO chat_contact_links (user_id, contact_id, created_at) VALUES ('@alice:example.com', ?1, 1)", [&aid]).map_err(|e| e.to_string()).map(|_| ())
    })
    .await;
    dav.lock().unwrap().refuse_delete = true;

    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &w.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "partial", "{rep:?}");
    assert!(card(&dav, "alice.vcf").is_some());
    assert!(card(&dav, "alice-work.vcf").unwrap().contains("alice@example.com"));
    // Handed over before the delete was tried.
    let link = f.sql_text("SELECT contact_id FROM chat_contact_links WHERE user_id = ?1", "@alice:example.com".into()).await;
    assert_eq!(link.as_deref(), Some(w.id.as_str()));

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(card(&dav, "alice-work.vcf").unwrap().matches("EMAIL").count(), 1);
    let link = f.sql_text("SELECT contact_id FROM chat_contact_links WHERE user_id = ?1", "@alice:example.com".into()).await;
    assert_eq!(link.as_deref(), Some(a.id.as_str()));
    assert!(f.by_id(&a.id).await.is_some());
}

#[tokio::test]
async fn a_carddav_card_changed_right_before_its_delete_is_kept() {
    let (base, dav) = dav_with(&[("alice.vcf", ALICE), ("alice-work.vcf", ALICE_WORK)], true).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();
    let changed = ALICE_WORK.replace("END:VCARD", "NOTE:New desk\r\nEND:VCARD");
    dav.lock().unwrap().change_before_delete = Some(changed.clone());

    let (_, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "partial", "{rep:?}");
    assert_eq!((part(&rep, &w.id).state.as_str(), part(&rep, &w.id).error.as_str()), ("deleting", "conflict"));
    assert_eq!(dav.lock().unwrap().writes.iter().filter(|w| w.0 == "DELETE").count(), 1, "not tried again with the newer etag");
    assert_eq!(card(&dav, "alice-work.vcf").unwrap(), changed);
}

#[tokio::test]
async fn a_carddav_pair_sharing_an_address_both_come_back_on_undo() {
    // The second card has an address of its own first, then the first card's.
    let twin = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:alice-twin\r\nFN:Alice Example\r\nEMAIL:alice@home.example\r\nEMAIL:alice@example.com\r\nTEL:+46 8 222 22 22\r\nEND:VCARD\r\n";
    let (base, dav) = dav_with(&[("alice.vcf", ALICE), ("alice-twin.vcf", twin)], true).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let t = f.by_email("alice@home.example").await.unwrap();
    assert_ne!(a.id, t.id);

    let mut fields = both("Alice Example");
    fields.emails = entries(&["alice@example.com", "alice@home.example"]);
    fields.company = String::new();
    let (done, rep) = f.merge_in_book(&[&a.id, &t.id], &a.id, Some(fields)).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    assert!(card(&dav, "alice-twin.vcf").is_none());

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    assert_eq!(card(&dav, "alice-twin.vcf").unwrap(), twin);
    assert!(!card(&dav, "alice.vcf").unwrap().contains("home.example"));
    assert_eq!(f.by_email("alice@home.example").await.unwrap().id, t.id);
    assert_eq!(f.by_email("alice@example.com").await.unwrap().id, a.id);
}

#[tokio::test]
async fn what_rave_does_not_read_of_a_carddav_duplicate_goes_to_the_one_that_stays_and_back_on_undo() {
    let work = ALICE_WORK.replace("END:VCARD", "NICKNAME:Ali\r\nitem1.URL:https://alice.example\r\nitem1.X-ABLabel:_$!<HomePage>!$_\r\nCATEGORIES:Friends\r\nEND:VCARD");
    let (base, dav) = dav_with(&[("alice.vcf", ALICE), ("alice-work.vcf", &work)], true).await;
    let f = Fx::new(&[]).await;
    f.add_dav(&base).await;
    let a = f.by_email("alice@example.com").await.unwrap();
    let w = f.by_email("alice@work.example").await.unwrap();

    let (done, rep) = f.merge_in_book(&[&a.id, &w.id], &a.id, Some(both("Alice Example"))).await.unwrap();
    assert_eq!(rep.state, "done", "{rep:?}");
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(c.contains("NICKNAME:Ali") && c.contains("item1.URL:https://alice.example") && c.contains("CATEGORIES:Friends"), "{c}");
    assert!(card(&dav, "alice-work.vcf").is_none());

    f.undo_in_book(done.id, UndoMode::Ask).await.unwrap();
    let c = card(&dav, "alice.vcf").unwrap();
    assert!(!c.contains("NICKNAME") && !c.contains("URL") && !c.contains("CATEGORIES") && !c.contains("work.example"), "{c}");
    assert_eq!(card(&dav, "alice-work.vcf").unwrap(), work, "put back as it was");
}
