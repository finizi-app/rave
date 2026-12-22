//! Finding duplicate contacts: normalisation, the score of the design's
//! examples, the false-positive guards on a made-up family and company, the
//! suggested merged contact, dismissals.

use super::*;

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

fn with_emails(mut c: Contact, emails: &[&str]) -> Contact {
    c.emails = emails.iter().map(|e| Entry::from(*e)).collect();
    c
}

fn pair(a: &Contact, b: &Contact) -> (i32, Vec<Reason>) {
    let (s, r) = score(&prepare(a, Some("46")), &prepare(b, Some("46")), &HashSet::new());
    (s, r.into_iter().collect())
}

fn ids(groups: &[Group]) -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> = groups
        .iter()
        .map(|g| {
            let mut m: Vec<String> = g.members.iter().map(|c| c.id.clone()).collect();
            m.sort();
            m
        })
        .collect();
    v.sort();
    v
}

#[test]
fn addresses_compare_lower_case_in_ascii_with_gmails_rules_and_weak_tags_and_roles() {
    let a = address(" Anna.Berg+news@GoogleMail.com. ").unwrap();
    assert_eq!((a.exact.as_str(), a.gmail.as_deref()), ("anna.berg+news@googlemail.com", Some("annaberg@gmail.com")));
    assert_eq!(address("annaberg@gmail.com").unwrap().gmail.as_deref(), Some("annaberg@gmail.com"));
    let idn = address("bo@exämple.com").unwrap();
    assert_eq!(idn.exact, "bo@xn--exmple-cua.com");
    assert_eq!(address("bo@xn--exmple-cua.com").unwrap().exact, idn.exact);
    let tagged = address("bo+shop@example.com").unwrap();
    assert_eq!((tagged.base.as_str(), tagged.gmail), ("bo@example.com", None));
    assert!(address("info@example.com").unwrap().role && address("no-reply@example.com").unwrap().role);
    assert!(!address("anna@example.com").unwrap().role);
    assert!(address("not an address").is_none() && address("@example.com").is_none());
}

#[test]
fn phones_compare_however_written_with_the_default_country_code() {
    let intl = phone("+46 70-000 00 01", None).unwrap();
    assert_eq!(intl, Phone { digits: "46700000001".into(), intl: true });
    assert_eq!(phone("0046 70 000 00 01", None).unwrap(), intl);
    assert_eq!(phone("+46 (0)70 000 00 01", None).unwrap(), intl);
    assert_eq!(phone("070-000 00 01", Some("46")).unwrap(), intl);
    // Without a default country: compared by the end of the number.
    let national = phone("070-000 00 01", None).unwrap();
    assert!(!national.intl && same_phone(&national, &intl));
    // Another country's number with that ending is another number.
    assert!(!same_phone(&phone("+47 70 000 00 01", None).unwrap(), &intl));
    assert!(!same_phone(&phone("070-000 00 09", Some("46")).unwrap(), &intl));
    assert!(phone("ask at reception", None).is_none() && phone("123", None).is_none());
}

#[test]
fn the_country_code_is_guessed_from_the_contacts_numbers() {
    assert_eq!(calling_code("46700000001"), Some("46"));
    assert_eq!(calling_code("15550100002"), Some("1"));
    assert_eq!(calling_code("358401234567"), Some("358"));
    assert_eq!(calling_code("4021234567"), Some("40"));
    let phones = ["+46 70 000 00 01", "070-000 00 02", "+46 8 123 456 78", "+358 40 123 4567", "0047 22 00 00 00"];
    assert_eq!(guess_country(phones.into_iter()).as_deref(), Some("46"));
    assert_eq!(guess_country(["070-000 00 02"].into_iter()), None, "only national numbers: no guess");
    assert!(valid_country("46") && valid_country("1") && valid_country("358"));
    assert!(!valid_country("046") && !valid_country("") && !valid_country("4a") && !valid_country("3581"));
}

#[test]
fn names_fold_nordic_and_german_letters_turn_last_first_and_drop_titles() {
    assert_eq!(name("Berg, Anna").tokens, ["anna", "berg"]);
    assert_eq!(name("Anna Berg").tokens, ["anna", "berg"]);
    for n in ["Jönsson", "Jonsson", "Joensson"] {
        assert_eq!(name(n).tokens, ["jonsson"], "{n}");
    }
    assert_eq!(name("Åsa").tokens, name("Asa").tokens);
    assert_eq!(name("Müller").tokens, name("Mueller").tokens);
    assert_eq!(name("Bæk").tokens, name("Baek").tokens);
    assert_eq!(name("Dr. Anna-Lena Berg").tokens, ["anna", "lena", "berg"]);
    assert_eq!(name("Anna Berg (work)").tokens, ["anna", "berg"]);
    assert_eq!(name("A. Berg").tokens, ["a", "berg"]);
    // Only an address or a number: no name.
    assert!(name("anna@example.com").tokens.is_empty() && name("+46 70 000 00 01").tokens.is_empty());
    // Not "Last, First": more than one comma, or not only letters.
    assert_eq!(name("Example AB, Sales, Stockholm").tokens, ["example", "ab", "sales", "stockholm"]);
    assert!((jaro_winkler("martha", "marhta") - 0.961).abs() < 0.001);
    assert_eq!(jaro_winkler("anna", "anna"), 1.0);
}

#[test]
fn the_designs_examples_score_as_expected() {
    // Same address and name ("Last, First").
    let a = c("a", "Anna Berg", "anna@example.com", &[]);
    let b = with_emails(c("b", "Berg, Anna", "", &["+46 70 000 00 01"]), &["anna@example.com"]);
    assert_eq!(pair(&a, &b), (100, vec![Reason::SameEmail, Reason::SameName]));
    // Same phone, national and international.
    let a = c("a", "Anna Berg", "", &["070-000 00 01"]);
    let b = c("b", "Anna Berg (work)", "", &["+46 70 000 00 01"]);
    assert_eq!(pair(&a, &b), (85, vec![Reason::SamePhone, Reason::SameName]));
    // Same photo, the name with and without its ring.
    let mut a = c("a", "Åsa Lind", "", &[]);
    let mut b = c("b", "Asa Lind", "", &[]);
    (a.photo, b.photo) = ("v1".into(), "v1".into());
    assert_eq!(pair(&a, &b), (80, vec![Reason::SamePhoto, Reason::SameName]));
    // The same name and nothing else: possible at most.
    assert_eq!(pair(&c("a", "Anna Berg", "", &[]), &c("b", "Anna Berg", "", &[])).0, 50);
    let (mut x, mut y) = (c("a", "Anna Berg", "", &[]), c("b", "Anna Berg", "", &[]));
    (x.birthday, y.birthday) = ("1980-04-12".into(), "1980-04-12".into());
    assert_eq!(pair(&x, &y).0, 50, "a birthday is no address, phone or photo");
    // A family's address: two people.
    let a = with_emails(c("a", "Anna Berg", "", &[]), &["familjen.berg@example.com"]);
    let b = with_emails(c("b", "Erik Berg", "", &[]), &["familjen.berg@example.com"]);
    assert_eq!(pair(&a, &b).0, 40);
    // A role address: weak.
    let a = c("a", "Support", "info@example.com", &[]);
    let mut b = with_emails(c("b", "Bo Ek", "", &[]), &["info@example.com"]);
    b.company = "Example AB".into();
    assert!(pair(&a, &b).0 < POSSIBLE);
    // Different birthdays count against.
    let (mut x, mut y) = (c("a", "Anna Berg", "anna@example.com", &[]), with_emails(c("b", "Anna Berg", "", &[]), &["anna@example.com"]));
    (x.birthday, y.birthday) = ("1980-04-12".into(), "1982-01-03".into());
    assert_eq!(pair(&x, &y).0, 50);
    // An initial, a typo, a middle name.
    assert_eq!(pair(&c("a", "A. Berg", "", &["070-000 00 01"]), &c("b", "Anna Berg", "", &["070-000 00 01"])), (60, vec![Reason::SamePhone, Reason::SimilarName]));
    assert_eq!(pair(&c("a", "Anna Bergström", "", &["070-000 00 01"]), &c("b", "Anna Bergstöm", "", &["070-000 00 01"])).0, 65);
    assert_eq!(pair(&c("a", "Anna Maria Berg", "", &["070-000 00 01"]), &c("b", "Anna Berg", "", &["070-000 00 01"])).0, 70);
    // A company's card and a person at it: their shared number is halved.
    let mut firm = c("a", "", "", &["08-765 432 10"]);
    firm.company = "Example AB".into();
    assert_eq!(pair(&firm, &c("b", "Bo Ek", "", &["+46 8 765 432 10"])).0, 22);
    // Gmail's dots.
    assert_eq!(pair(&c("a", "Bo", "bo.ek@gmail.com", &[]), &c("b", "", "boek@googlemail.com", &[])).0, 50);
}

#[test]
fn a_family_and_a_company_sharing_addresses_and_numbers_give_only_the_real_duplicates() {
    let family = ["Anna", "Erik", "Lisa", "Olle"].map(|n| {
        with_emails(c(&n.to_lowercase(), &format!("{n} Berg"), &format!("{}@example.org", n.to_lowercase()), &["08-123 456 78"]), &["familjen.berg@example.com"])
    });
    let mut contacts: Vec<Contact> = family.to_vec();
    // Anna again, from an old phone: her cell and the family's address.
    contacts.push(with_emails(c("anna-old", "Berg, Anna", "", &["+46 8 123 456 78", "+46 70 111 22 33"]), &["familjen.berg@example.com"]));
    contacts[0].phones.push(Entry::from("070-111 22 33"));
    // A company: a switchboard and info@ for everyone.
    for (id, n) in [("bo", "Bo Ek"), ("cecilia", "Cecilia Holm"), ("dan", "Dan Ek")] {
        let mut p = with_emails(c(id, n, &format!("{id}@example.net"), &["+46 8 765 432 10"]), &["info@example.net"]);
        p.company = "Example AB".into();
        contacts.push(p);
    }
    // Bo again, imported from a vCard file.
    let mut bo = with_emails(c("bo-import", "Bo Ek", "", &["08-765 432 10"]), &["bo@example.net"]);
    bo.company = "Example AB".into();
    contacts.push(bo);
    let found = groups(&contacts, Some("46"), &HashSet::new());
    assert_eq!(ids(&found), [vec!["anna", "anna-old"], vec!["bo", "bo-import"]]);
    assert!(found.iter().all(|g| g.likely && g.mergeable));
}

#[test]
fn one_person_saved_three_times_is_one_group() {
    let contacts: Vec<Contact> = (1..=3).map(|i| with_emails(c(&format!("anna{i}"), "Anna Berg", "", &[]), &["anna@example.com"])).collect();
    let found = groups(&contacts, None, &HashSet::new());
    assert_eq!(ids(&found), [vec!["anna1", "anna2", "anna3"]]);
    assert!(found[0].likely);
}

#[test]
fn groups_join_pairs_and_say_how_sure_they_are() {
    // a–b likely, b–c only possible: the group is possible.
    let a = c("a", "Anna Berg", "anna@example.com", &[]);
    let b = with_emails(c("b", "Anna Berg", "", &["070-000 00 01"]), &["anna@example.com"]);
    let x = c("x", "Anna Berg", "", &[]);
    let found = groups(&[a.clone(), b.clone(), x], Some("46"), &HashSet::new());
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].members.len(), found[0].likely, found[0].score), (3, false, 100));
    // Dismissed pairs are not suggested.
    let dismissed: HashSet<_> = [pair_key("b", "a")].into();
    assert!(groups(&[a, b], Some("46"), &dismissed).is_empty());
}

#[test]
fn the_suggested_merge_keeps_everything_once_and_names_the_choices() {
    let mut a = c("a", "Asa Lind", "asa@example.com", &["070-000 00 02"]);
    a.notes = "Met at the fair".into();
    a.updated_at = "2026-02-01 00:00:00".into();
    let mut b = with_emails(c("b", "Åsa Lind", "", &["+46 70 000 00 02", "08-1"]), &["Asa@Example.com", "asa@example.org"]);
    b.company = "Example AB".into();
    b.notes = "Plays chess".into();
    b.birthday = "--04-12".into();
    b.photo = "v1".into();
    let f = default_fields(&[a.clone(), b.clone()], "a");
    assert_eq!(f.name, "Åsa Lind");
    assert_eq!(crate::db::contacts::values(&f.emails), ["asa@example.com", "asa@example.org"]);
    assert_eq!(crate::db::contacts::values(&f.phones), ["070-000 00 02", "08-1"]);
    assert_eq!((f.company.as_str(), f.birthday.as_str(), f.photo_from.as_str()), ("Example AB", "--04-12", "b"));
    assert_eq!(f.notes, "Met at the fair\n\nPlays chess");
    assert!(conflicts(&[a.clone(), b.clone()]).is_empty());
    // The one with more filled in stays by default.
    assert_eq!(default_survivor(&[a.clone(), b.clone()]), "b");
    // Choices: two names, two companies, two days, two photos.
    let mut a2 = a.clone();
    (a2.name, a2.company, a2.birthday, a2.photo) = ("Åsa Lindqvist".into(), "Other AB".into(), "1980-01-01".into(), "v2".into());
    assert_eq!(conflicts(&[a2, b.clone()]), ["name", "company", "birthday", "photo"]);
    let mut a3 = a.clone();
    a3.birthday = "1980-04-12".into();
    assert!(conflicts(&[a3, b]).is_empty(), "a day without the year agrees with the full date");
    // "Last, First" gives way to the same name written straight.
    let f = default_fields(&[c("a", "Berg, Anna", "", &[]), c("b", "Anna Berg", "", &[])], "a");
    assert_eq!(f.name, "Anna Berg");
}

#[test]
fn dismissals_are_remembered_and_undone() {
    let conn = crate::db::pool::open_test_db();
    crate::db::contacts::upsert_contact(&conn, &c("a", "Anna Berg", "anna@example.com", &[])).unwrap();
    crate::db::contacts::upsert_contact(&conn, &with_emails(c("b", "Berg, Anna", "", &[]), &["anna@example.com"])).unwrap();
    let v = view(&conn).unwrap();
    assert_eq!((v.groups.len(), v.dismissed.len()), (1, 0));
    set_dismissed(&conn, &["b".into(), "a".into()], true, 5).unwrap();
    let v = view(&conn).unwrap();
    assert_eq!((v.groups.len(), v.dismissed.len(), v.dismissed[0].created_at), (0, 1, 5));
    set_dismissed(&conn, &["a".into(), "b".into()], false, 6).unwrap();
    assert_eq!(view(&conn).unwrap().groups.len(), 1);
    // The default country code: guessed, or chosen.
    assert_eq!(v.phone_country, PhoneCountry::default());
    crate::db::contacts::upsert_contact(&conn, &c("c", "Cecilia", "", &["+358 40 123 4567"])).unwrap();
    set_phone_country(&conn, Some("46")).unwrap();
    let pc = phone_country(&conn, &all_contacts(&conn).unwrap()).unwrap();
    assert_eq!((pc.chosen.as_deref(), pc.guessed.as_deref(), pc.effective()), (Some("46"), Some("358"), Some("46")));
    set_phone_country(&conn, None).unwrap();
    assert_eq!(phone_country(&conn, &all_contacts(&conn).unwrap()).unwrap().effective(), Some("358"));
}

#[test]
fn any_two_contacts_can_be_previewed_for_a_merge_the_one_dropped_on_kept() {
    let conn = crate::db::pool::open_test_db();
    crate::db::contacts::upsert_contact(&conn, &c("a", "Anna Berg", "anna@example.com", &["070-000 00 01"])).unwrap();
    crate::db::contacts::upsert_contact(&conn, &c("m", "Mamma", "", &["+46 70 000 00 01"])).unwrap();
    let mut card = c("k", "Kim Lind", "kim@example.org", &[]);
    card.book_id = Some(3);
    crate::db::contacts::upsert_contact(&conn, &card).unwrap();
    // Not suggested (another name), merged anyway: Mamma dragged onto Anna.
    let g = preview(&conn, "a", "m").unwrap().unwrap();
    assert_eq!(g.members.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a", "m"]);
    assert_eq!(g.defaults.name, "Anna Berg");
    assert!(g.mergeable);
    assert!(g.reasons.contains(&Reason::SamePhone));
    assert!(g.conflicts.contains(&"name"));
    // The other way round, Mamma kept (the fuller name still suggested).
    let g = preview(&conn, "m", "a").unwrap().unwrap();
    assert_eq!((g.members[0].id.as_str(), g.defaults.name.as_str()), ("m", "Anna Berg"));
    // An address book's card: the other is folded into it, whichever was dropped on which.
    let g = preview(&conn, "a", "k").unwrap().unwrap();
    assert!(g.mergeable && g.into_card && g.blocked.is_none());
    assert_eq!((g.members[0].id.as_str(), g.defaults.name.as_str()), ("k", "Kim Lind"));
    assert_eq!(g.defaults.emails.len(), 2);
    // Two cards of one book: merged there when Rave can write to it, else
    // said why (no book row here: not writable); of two books, linked.
    let mut card2 = c("k2", "Kim Lind", "kim@example.net", &[]);
    card2.book_id = Some(3);
    crate::db::contacts::upsert_contact(&conn, &card2).unwrap();
    let g = preview(&conn, "k", "k2").unwrap().unwrap();
    assert_eq!((g.mergeable, g.in_book, g.blocked), (false, false, Some("read_only")));
    conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
    conn.execute("INSERT INTO card_books (id, source_id, remote_id, name, can_write) VALUES (3, 1, 'book', 'Book', 1)", []).unwrap();
    let g = preview(&conn, "k", "k2").unwrap().unwrap();
    assert_eq!((g.mergeable, g.in_book, g.blocked), (true, true, None));
    assert_eq!(g.members[0].id, "k", "a card of the book stays");
    card2.book_id = Some(4);
    crate::db::contacts::upsert_contact(&conn, &card2).unwrap();
    assert_eq!(preview(&conn, "k2", "k").unwrap().unwrap().blocked, Some("books"));
    assert!(preview(&conn, "a", "a").unwrap().is_none());
    assert!(preview(&conn, "a", "gone").unwrap().is_none());
}

/// 10 000 made-up contacts (with a few hundred duplicates) are scored well
/// within the budget. Run with `cargo test --release -- --ignored`.
#[test]
#[ignore]
fn ten_thousand_contacts_are_scored_quickly() {
    let first = ["Anna", "Bo", "Cecilia", "Dan", "Eva", "Filip", "Greta", "Hugo", "Ida", "Jon"];
    let last = ["Berg", "Ek", "Holm", "Lind", "Nord", "Strand", "Sund", "Vik", "Ås", "Öst"];
    let contacts: Vec<Contact> = (0..10_000)
        .map(|i| {
            let n = format!("{} {} {}", first[i % 10], last[(i / 10) % 10], i / 100);
            let mut x = c(&format!("c{i}"), &n, &format!("p{}@example.com", i % 9_700), &[&format!("+46 70 {:07}", i % 9_800)]);
            if i >= 9_700 {
                x.email = String::new();
                x.emails = vec![Entry::from(format!("p{}@example.com", i % 9_700).as_str())];
            }
            x
        })
        .collect();
    let t = std::time::Instant::now();
    let found = groups(&contacts, Some("46"), &HashSet::new());
    let took = t.elapsed();
    assert!(!found.is_empty());
    assert!(took < std::time::Duration::from_millis(200), "{took:?}");
}
