//! Chat people who look like a contact: the number a WhatsApp ghost carries
//! (certain, through the default country code), a WhatsApp LID named after
//! a number (certain), a number as display name elsewhere (never certain), names (possible at most, with the given-name guard),
//! people left out (linked, named by number already, dismissed), and links
//! logged and undone one by one, also after a merge.

use super::*;
use crate::db::contacts::Entry;
use crate::db::pool::open_test_db;

const NOW: i64 = 1_800_000_000;

fn c(id: &str, name: &str, email: &str, phones: &[&str]) -> Contact {
    Contact {
        id: id.into(),
        name: name.into(),
        email: email.into(),
        phones: phones.iter().map(|p| Entry::from(*p)).collect(),
        source: "manual".into(),
        created_at: "2026-01-01 00:00:00".into(),
        updated_at: "2026-01-01 00:00:00".into(),
        ..Contact::default()
    }
}

fn p(user_id: &str, name: &str, network: &str) -> ChatPerson {
    ChatPerson { user_id: user_id.into(), name: name.into(), network: network.into(), avatar: None }
}

fn book() -> Vec<Contact> {
    vec![
        c("anna", "Anna Berg", "anna@example.com", &["070-000 00 01"]),
        c("erik", "Erik Berg", "erik@example.com", &["070-000 00 02"]),
        // The family's landline: three people.
        c("home1", "Bo Lind", "", &["08-000 00 09"]),
        c("home2", "Cai Lind", "", &["08-000 00 09"]),
        c("home3", "Dag Lind", "", &["08-000 00 09"]),
        c("sara", "Sara Holm", "sara@example.org", &[]),
        c("sara2", "Sara Holmberg", "", &[]),
    ]
}

fn found(people: &[ChatPerson]) -> Vec<(String, String, i32, bool)> {
    suggest(&book(), people, &HashSet::new(), &HashSet::new(), Some("46"))
        .into_iter()
        .map(|s| (s.person.user_id, s.contact.id, s.score, s.certain))
        .collect()
}

#[test]
fn the_number_a_whatsapp_ghost_carries_is_certain() {
    // Push name "Mamma": the number (national in the contact) says who it is.
    let got = found(&[p("@whatsapp_46700000001:chat.example.com", "Mamma", "whatsapp")]);
    assert_eq!(got, [("@whatsapp_46700000001:chat.example.com".into(), "anna".into(), 90, true)]);
    // Without a default country code the end of the number still matches.
    let got = suggest(&book(), &[p("@whatsapp_46700000001:chat.example.com", "Anna", "whatsapp")], &HashSet::new(), &HashSet::new(), None);
    assert_eq!(got.len(), 1);
    assert!(got[0].certain);
    assert!(got[0].reasons.contains(&Reason::SamePhone));
}

#[test]
fn only_whatsapp_ghosts_carry_numbers() {
    // Telegram ids are digits too, but no phone number.
    assert!(found(&[p("@telegram_46700000001:chat.example.com", "T", "telegram")]).is_empty());
    assert!(carried_number("@whatsapp_lid-123456789:chat.example.com", "whatsapp").is_none());
    assert_eq!(carried_number("@whatsapp_46700000001:chat.example.com", "whatsapp").unwrap().digits, "46700000001");
}

#[test]
fn a_shared_number_or_another_given_name_is_only_possible() {
    // The family landline: held by three people, no evidence at all.
    assert!(found(&[p("@whatsapp_4680000009:chat.example.com", "Home", "whatsapp")]).is_empty());
    // Erik's number, but the ghost calls itself Anna Berg: worth a look, not certain.
    let got = found(&[p("@whatsapp_46700000002:chat.example.com", "Anna Berg", "whatsapp")]);
    let erik = got.iter().find(|g| g.1 == "erik").unwrap();
    assert_eq!((erik.2, erik.3), (60, false));
    // Anna is suggested too (same name), so nothing is certain for this person.
    assert!(got.iter().any(|g| g.1 == "anna"));
    assert!(got.iter().all(|g| !g.3));
}

#[test]
fn a_whatsapp_lid_named_after_a_number_one_contact_has_is_certain() {
    // The bridge names a LID ghost without a push name after its number.
    let got = found(&[p("@whatsapp_lid-123456789012:chat.example.com", "+46 70 000 00 01", "whatsapp")]);
    assert_eq!(got, [("@whatsapp_lid-123456789012:chat.example.com".into(), "anna".into(), 90, true)]);
    // Written nationally, through the default country code.
    let got = found(&[p("@whatsapp_lid-5:chat.example.com", "070-000 00 02", "whatsapp")]);
    assert_eq!(got, [("@whatsapp_lid-5:chat.example.com".into(), "erik".into(), 90, true)]);
    // A number two contacts have: worth a look only; one three share: nothing.
    let mut two = book();
    two.push(c("anna2", "Anna Lind", "", &["+46 70 000 00 01"]));
    let got = suggest(&two, &[p("@whatsapp_lid-6:chat.example.com", "+46 70 000 00 01", "whatsapp")], &HashSet::new(), &HashSet::new(), Some("46"));
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|s| !s.certain && s.score < LIKELY), "{got:?}");
    assert!(found(&[p("@whatsapp_lid-7:chat.example.com", "08-000 00 09", "whatsapp")]).is_empty());
    // The LID's digits are no number.
    assert!(carried_number("@whatsapp_lid-46700000001:chat.example.com", "whatsapp").is_none());
    assert!(found(&[p("@whatsapp_lid-46700000001:chat.example.com", "Someone", "whatsapp")]).is_empty());
}

#[test]
fn a_number_as_display_name_elsewhere_is_a_claim() {
    // Signal and Telegram names are the person's own.
    let got = found(&[p("@signal_0f0e7a3c:chat.example.com", "070-000 00 01", "signal")]);
    assert_eq!(got, [("@signal_0f0e7a3c:chat.example.com".into(), "anna".into(), 60, false)]);
    let got = found(&[p("@telegram_5:chat.example.com", "+46 70 000 00 01", "telegram")]);
    assert_eq!(got.len(), 1);
    assert!(!got[0].3);
}

#[test]
fn names_alone_are_possible_at_most() {
    let got = found(&[p("@slack_t1-u1:chat.example.com", "Sara Holm", "slack"), p("@telegram_5:chat.example.com", "Anna Berg", "telegram")]);
    assert!(got.contains(&("@slack_t1-u1:chat.example.com".into(), "sara".into(), 50, false)));
    assert!(got.contains(&("@telegram_5:chat.example.com".into(), "anna".into(), 50, false)));
    // Another given name of the same family: never.
    assert!(found(&[p("@carol:example.org", "Carl Berg", "matrix")]).is_empty());
    // One word: not enough.
    assert!(found(&[p("@anna:example.org", "Anna", "matrix")]).is_empty());
}

#[test]
fn people_linked_named_by_number_or_dismissed_are_left_out() {
    let people = [
        p("@whatsapp_46700000001:chat.example.com", "Anna B", "whatsapp"),
        p("@slack_t1-u1:chat.example.com", "Sara Holm", "slack"),
        // Named after the number it carries, which a contact has: chat already shows "Anna Berg".
        p("@whatsapp_46700000001:chat2.example.com", "+46 70 000 00 01", "whatsapp"),
    ];
    let linked: HashSet<String> = ["@whatsapp_46700000001:chat.example.com".to_string()].into();
    let dismissed: HashSet<(String, String)> = [("@slack_t1-u1:chat.example.com".to_string(), "sara".to_string())].into();
    let got = suggest(&book(), &people, &linked, &dismissed, Some("46"));
    assert!(got.is_empty(), "{got:?}");
    // The same person twice (two accounts): suggested once.
    let twice = [p("@slack_t1-u1:chat.example.com", "Sara Holm", "slack"), p("@slack_t1-u1:chat.example.com", "Sara Holm", "slack")];
    assert_eq!(suggest(&book(), &twice, &HashSet::new(), &HashSet::new(), None).iter().filter(|s| s.contact.id == "sara").count(), 1);
}

fn save_book(conn: &Connection) {
    for x in book() {
        db::contacts::upsert_contact(conn, &x).unwrap();
    }
}

fn link_of(conn: &Connection, user_id: &str) -> Option<String> {
    db::chat_links::list(conn).unwrap().into_iter().find(|l| l.user_id == user_id).map(|l| l.contact_id)
}

#[test]
fn links_are_logged_and_each_undone_on_its_own() {
    let conn = open_test_db();
    save_book(&conn);
    let (wa, slack) = ("@whatsapp_46700000001:chat.example.com", "@slack_t1-u1:chat.example.com");
    let one = link(&conn, wa, "anna", "Mamma", Some("run"), NOW).unwrap();
    let two = link(&conn, slack, "sara", "Sara Holm", Some("run"), NOW).unwrap();
    assert_eq!(link_of(&conn, wa).as_deref(), Some("anna"));
    // Linked already: refused, the link stays.
    assert_eq!(link(&conn, wa, "erik", "Mamma", None, NOW), Err(LinkError::Linked));
    assert_eq!(link(&conn, "@x:example.org", "nobody", "", None, NOW), Err(LinkError::NoContact));
    assert_eq!(link(&conn, "not an id", "anna", "", None, NOW), Err(LinkError::Invalid));
    let listed = recent(&conn, NOW).unwrap();
    assert_eq!(listed.iter().map(|l| l.id).collect::<Vec<_>>(), [two, one]);
    assert_eq!(listed[1].contact.as_ref().unwrap().name, "Anna Berg");
    // Undo one: the other stays.
    undo(&conn, one, NOW).unwrap();
    assert_eq!(link_of(&conn, wa), None);
    assert_eq!(link_of(&conn, slack).as_deref(), Some("sara"));
    assert_eq!(undo(&conn, one, NOW), Err(UndoLinkError::Gone));
    assert_eq!(undo(&conn, 999, NOW), Err(UndoLinkError::NotFound));
    let listed = recent(&conn, NOW).unwrap();
    assert!(!listed.iter().find(|l| l.id == one).unwrap().can_undo);
    // Linked by hand to someone else since: not undone.
    db::chat_links::set(&conn, slack, "sara2", NOW).unwrap();
    assert_eq!(undo(&conn, two, NOW), Err(UndoLinkError::Changed));
    assert_eq!(link_of(&conn, slack).as_deref(), Some("sara2"));
    // Unlinked by hand since: just marked undone.
    let three = link(&conn, wa, "anna", "Mamma", None, NOW).unwrap();
    db::chat_links::remove(&conn, wa).unwrap();
    undo(&conn, three, NOW).unwrap();
    // Older than 30 days: gone from the list.
    assert!(recent(&conn, NOW + 31 * 24 * 3600).unwrap().is_empty());
}

#[test]
fn a_link_followed_into_a_merge_is_still_undone() {
    let conn = open_test_db();
    save_book(&conn);
    db::contacts::upsert_contact(&conn, &c("anna2", "Anna Berg", "anna@example.org", &[])).unwrap();
    let wa = "@whatsapp_46700000001:chat.example.com";
    let id = link(&conn, wa, "anna2", "Mamma", None, NOW).unwrap();
    let members: Vec<Contact> = ["anna", "anna2"].iter().map(|m| db::contacts::get_contact(&conn, m).unwrap().unwrap()).collect();
    let input = crate::contacts::merge::MergeInput {
        members: vec!["anna".into(), "anna2".into()],
        survivor: "anna".into(),
        token: duplicates::token(&members),
        fields: None,
    };
    crate::contacts::merge::merge(&conn, &input, None, NOW, false).unwrap();
    assert_eq!(link_of(&conn, wa).as_deref(), Some("anna"));
    assert_eq!(recent(&conn, NOW).unwrap()[0].contact.as_ref().unwrap().id, "anna");
    undo(&conn, id, NOW).unwrap();
    assert_eq!(link_of(&conn, wa), None);
}

#[test]
fn not_the_same_is_remembered_and_shown() {
    let conn = open_test_db();
    save_book(&conn);
    let slack = "@slack_t1-u1:chat.example.com";
    set_dismissed(&conn, slack, "sara", "Sara Holm", true, NOW).unwrap();
    let v = view(&conn, Some(&[p(slack, "Sara Holm", "slack")]), NOW).unwrap();
    assert!(v.available);
    assert!(v.suggestions.iter().all(|s| s.contact.id != "sara"));
    assert_eq!(v.dismissed.len(), 1);
    assert_eq!(v.dismissed[0].name, "Sara Holm");
    assert_eq!(v.dismissed[0].contact.as_ref().unwrap().name, "Sara Holm");
    set_dismissed(&conn, slack, "sara", "", false, NOW).unwrap();
    let v = view(&conn, Some(&[p(slack, "Sara Holm", "slack")]), NOW).unwrap();
    assert!(v.suggestions.iter().any(|s| s.contact.id == "sara"));
    assert_eq!(count(&conn, &[p(slack, "Sara Holm", "slack")]).unwrap(), 1);
    // Without chat: nothing to suggest, the lists still shown.
    let v = view(&conn, None, NOW).unwrap();
    assert!(!v.available && v.suggestions.is_empty());
}
