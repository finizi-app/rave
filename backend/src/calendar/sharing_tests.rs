//! `calendar::sharing` on its own: the V022 tables, the limits, roles,
//! leaving, the log, deleted and moved users, ids, and who may move an
//! event with guests. The route tests (`routes::tests::calendar_shares`)
//! go through the router with two and three users.

use super::*;

fn server() -> Connection {
    let mut c = Connection::open_in_memory().unwrap();
    crate::db::server::register_functions(&c).unwrap();
    crate::db::server::run_migrations_for_tests(&mut c);
    c
}

fn share(owner: &str, uid: &str, member: &str, role: Role) -> Share {
    Share {
        id: new_id(),
        owner_hash: owner.into(),
        owner_login: format!("{owner}@example.com"),
        calendar_uid: uid.into(),
        member_hash: member.into(),
        member_login: format!("{member}@example.com"),
        role,
        member_color: None,
        member_reminder: None,
        created_at: 1,
        created_by: format!("{owner}@example.com"),
        last_access_at: None,
    }
}

#[test]
fn v022_makes_the_tables_with_free_busy_reserved_and_one_row_per_member() {
    let c = server();
    let cols: Vec<String> = c
        .prepare("SELECT name FROM pragma_table_info('calendar_shares')")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for want in ["id", "owner_hash", "owner_login", "calendar_uid", "member_hash", "member_login", "role", "member_color", "member_reminder", "created_at", "created_by", "last_access_at"] {
        assert!(cols.iter().any(|c| c == want), "{want} missing in {cols:?}");
    }
    let insert = |id: &str, member: &str, role: &str| {
        c.execute(
            "INSERT INTO calendar_shares (id, owner_hash, owner_login, calendar_uid, member_hash, member_login, role, created_at, created_by)
             VALUES (?1, 'aa', 'alice@example.com', 'u1', ?2, 'm@example.com', ?3, 1, 'alice@example.com')",
            params![id, member, role],
        )
    };
    // Free/busy is allowed by the CHECK already (#20); anything else is not.
    insert("1", "bb", "freebusy").unwrap();
    insert("2", "cc", "read").unwrap();
    insert("3", "dd", "write").unwrap();
    assert!(insert("4", "ee", "admin").is_err());
    // One row per calendar and member.
    assert!(insert("5", "bb", "read").is_err());
    let indexes: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name IN ('calendar_shares', 'calendar_share_log')")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for want in ["calendar_shares_member", "calendar_shares_owner", "calendar_share_log_owner"] {
        assert!(indexes.iter().any(|i| i == want), "{want} missing");
    }
    c.execute("INSERT INTO calendar_share_log (at, owner_hash, calendar_uid, actor_login, event) VALUES (1, 'aa', 'u1', 'alice@example.com', 'added')", [])
        .unwrap();
}

#[test]
fn ids_are_random_hex_and_event_ids_name_their_share() {
    let a = new_id();
    assert_eq!(a.len(), 32);
    assert!(id_shape_ok(&a));
    assert_ne!(a, new_id());
    assert!(!id_shape_ok("ABCDEF0123456789abcdef0123456789"));
    assert!(!id_shape_ok("short"));
    assert!(!id_shape_ok("../../etc/passwd0123456789abcdef0"));
    let id = event_id(&a, "e1_20270301T090000");
    assert_eq!(parse_event_id(&id), Some((a.as_str(), "e1_20270301T090000")));
    assert_eq!(parse_event_id("share:nothex:e1"), None);
    assert_eq!(parse_event_id(&format!("share:{a}:")), None);
    assert_eq!(parse_event_id(&format!("share:{a}:x:y")), None);
    assert_eq!(parse_event_id("e1"), None);
    assert_eq!(quick_key(&a), format!("share:{a}"));
    assert!(crate::db::display_preferences::valid_calendar_quick_key(&quick_key(&a)));
}

#[test]
fn shares_once_per_member_within_the_limits_and_logged() {
    let c = server();
    let s = share("aa", "u1", "bb", Role::Read);
    assert!(matches!(add(&c, &s).unwrap(), Added::New(_)));
    let again = Share { id: new_id(), role: Role::Write, ..s.clone() };
    assert_eq!(add(&c, &again).unwrap(), Added::Exists(s.clone()));
    for i in 1..MAX_MEMBERS {
        assert!(matches!(add(&c, &share("aa", "u1", &format!("m{i}"), Role::Read)).unwrap(), Added::New(_)));
    }
    assert_eq!(add(&c, &share("aa", "u1", "late", Role::Read)).unwrap(), Added::MemberLimit);
    // Another calendar of the same owner has room.
    assert!(matches!(add(&c, &share("aa", "u2", "late", Role::Read)).unwrap(), Added::New(_)));
    for i in 0..MAX_SHARES_PER_MEMBER {
        let _ = add(&c, &share(&format!("o{i}"), "u", "busy", Role::Read)).unwrap();
    }
    assert_eq!(add(&c, &share("zz", "u", "busy", Role::Read)).unwrap(), Added::ShareLimit);
    let log = log_of(&c, "aa", "u1", 100).unwrap();
    assert_eq!(log.len(), MAX_MEMBERS as usize);
    assert_eq!(log.last().unwrap().event, "added");
    assert_eq!(log.last().unwrap().detail.as_deref(), Some("member=bb@example.com role=read"));
}

#[test]
fn only_the_owner_changes_roles_and_removes_only_the_member_leaves() {
    let c = server();
    let s = share("aa", "u1", "bb", Role::Write);
    add(&c, &s).unwrap();
    // Not by another owner, nor for another calendar of the same owner.
    assert!(set_role(&c, "cc", "u1", &s.id, Role::Read, "x", 2).unwrap().is_none());
    assert!(set_role(&c, "aa", "u2", &s.id, Role::Read, "x", 2).unwrap().is_none());
    assert_eq!(set_role(&c, "aa", "u1", &s.id, Role::Read, "alice@example.com", 2).unwrap().unwrap().role, Role::Write);
    assert_eq!(share_for_member(&c, &s.id, "bb").unwrap().unwrap().role, Role::Read);
    // The member's own view; another user's is not theirs to set.
    assert!(set_view(&c, &s.id, "cc", Some(Some("red".into())), None).unwrap().is_none());
    let v = set_view(&c, &s.id, "bb", Some(Some("red".into())), Some(Some(-1))).unwrap().unwrap();
    assert_eq!((v.member_color.as_deref(), v.member_reminder), (Some("red"), Some(-1)));
    let v = set_view(&c, &s.id, "bb", Some(None), None).unwrap().unwrap();
    assert_eq!((v.member_color, v.member_reminder), (None, Some(-1)));
    // Leaving is the member's; removing is the owner's.
    assert!(leave(&c, &s.id, "aa", 3).unwrap().is_none());
    assert!(remove_member(&c, "bb", "u1", &s.id, "x", 3).unwrap().is_none());
    assert!(leave(&c, &s.id, "bb", 3).unwrap().is_some());
    assert!(shares_for(&c, "bb").unwrap().is_empty());
    let events: Vec<String> = log_of(&c, "aa", "u1", 10).unwrap().into_iter().map(|l| l.event).collect();
    assert_eq!(events, ["left", "role_changed", "added"]);
}

#[test]
fn a_deleted_calendar_takes_its_members_and_users_go_or_move_with_their_rows() {
    let c = server();
    let s1 = share("aa", "u1", "bb", Role::Read);
    let s2 = share("aa", "u1", "cc", Role::Write);
    let s3 = share("cc", "u9", "aa", Role::Read);
    for s in [&s1, &s2, &s3] {
        add(&c, s).unwrap();
    }
    assert_eq!(remove_calendar(&c, "aa", "u1", "alice@example.com", 5).unwrap().len(), 2);
    assert!(members_of(&c, "aa", "u1").unwrap().is_empty());
    assert_eq!(log_of(&c, "aa", "u1", 1).unwrap()[0].event, "calendar_deleted");

    add(&c, &Share { id: new_id(), ..s1.clone() }).unwrap();
    move_user(&c, "aa", "a2").unwrap();
    assert_eq!(shares_of_owner(&c, "a2").unwrap().len(), 1);
    assert_eq!(shares_for(&c, "a2").unwrap().len(), 1);
    assert_eq!(memberships(&c, "a2").unwrap(), vec![Membership { owner: "cc@example.com".into(), calendar_uid: "u9".into(), role: Role::Read }]);
    // Deleted: what they shared goes for its members, what was shared with
    // them leaves the owner's list (logged there), their own log goes.
    let owned = forget_user(&c, "a2", 6).unwrap();
    assert_eq!(owned.len(), 1);
    assert!(shares_for(&c, "bb").unwrap().is_empty());
    assert!(members_of(&c, "cc", "u9").unwrap().is_empty());
    assert_eq!(log_of(&c, "cc", "u9", 1).unwrap()[0].event, "user_deleted");
    assert!(log_of(&c, "a2", "u1", 10).unwrap().is_empty());
}

#[test]
fn members_are_known_active_logins_also_on_other_mail_servers() {
    let c = server();
    c.execute_batch(
        "INSERT INTO users (login, user_hash, last_login_at) VALUES ('bob@example.com', 'bb', 1);
         INSERT INTO users (login, user_hash, disabled_at) VALUES ('carol@example.com', 'cc', 5);
         INSERT INTO users (login, user_hash) VALUES ('dave@example.org', 'dd');
         INSERT INTO custom_host_dirs (user_hash, login, imap_host) VALUES ('dd', 'dave@example.org', 'imap.example.org');",
    )
    .unwrap();
    assert_eq!(member_candidate(&c, " Bob@Example.com ").unwrap(), Some(("bb".into(), "bob@example.com".into())));
    assert_eq!(member_candidate(&c, "carol@example.com").unwrap(), None);
    assert_eq!(member_candidate(&c, "dave@example.org").unwrap(), Some(("dd".into(), "dave@example.org".into())));
    assert_eq!(member_candidate(&c, "nobody@example.com").unwrap(), None);
}

fn event(attendees: &str, created_by: Option<&str>) -> CalendarEvent {
    let conn = crate::db::pool::open_test_db();
    let e = db::calendar::create_event(
        &conn,
        &CreateEvent {
            title: "Planning".into(),
            description: String::new(),
            location: String::new(),
            start_time: "2027-03-01T09:00:00".into(),
            end_time: "2027-03-01T10:00:00".into(),
            all_day: false,
            recurrence_rule: None,
            attendees: attendees.into(),
            organizer: String::new(),
            status: "confirmed".into(),
            source: "manual".into(),
            source_uid: None,
            source_message_uid: None,
            source_message_folder: None,
            meeting_url: None,
            color: None,
            reminder_minutes: None,
            time_zone: None,
        },
    )
    .unwrap();
    CalendarEvent { created_by: created_by.map(str::to_string), ..e }
}

#[test]
fn only_the_organizer_moves_or_deletes_an_event_with_guests() {
    let guests = r#"["guest@example.org"]"#;
    let e = event(guests, Some("bob@example.com"));
    let owner = "alice@example.com";
    // Bob may still write the calendar.
    let who = Organizers { owner: owner.into(), members: vec!["bob@example.com".into(), "carol@example.com".into()] };
    let title_only = UpdateEvent { title: Some("New".into()), description: Some("x".into()), ..Default::default() };
    // The same times (as the form writes them) and guests in another order are no change.
    let same = UpdateEvent {
        title: Some("New".into()),
        start_time: Some("2027-03-01T09:00:00".into()),
        end_time: Some("2027-03-01T10:00:00".into()),
        all_day: Some(false),
        attendees: Some(r#"["Guest@Example.org"]"#.into()),
        ..Default::default()
    };
    let moved = UpdateEvent { start_time: Some("2027-03-01T11:00:00".into()), ..Default::default() };
    let more_guests = UpdateEvent { attendees: Some(r#"["guest@example.org","x@example.org"]"#.into()), ..Default::default() };
    let repeats = UpdateEvent { recurrence_rule: Some("FREQ=DAILY".into()), ..Default::default() };
    for actor in ["carol@example.com", owner] {
        assert_eq!(check_organizer(&e, Some(&title_only), actor, &who), Ok(()));
        assert_eq!(check_organizer(&e, Some(&same), actor, &who), Ok(()));
        for ch in [&moved, &more_guests, &repeats] {
            assert_eq!(check_organizer(&e, Some(ch), actor, &who), Err(ShareError::NotOrganizer));
        }
    }
    // Only the owner may delete it (or move it out of the calendar).
    assert_eq!(check_organizer(&e, None, "carol@example.com", &who), Err(ShareError::NotOrganizer));
    assert_eq!(check_organizer(&e, None, owner, &who), Ok(()));
    // The organizer (any spelling) may.
    assert_eq!(check_organizer(&e, Some(&moved), "Bob@Example.com", &who), Ok(()));
    assert_eq!(check_organizer(&e, None, "bob@example.com", &who), Ok(()));
    // No one recorded: the owner organizes. Without guests anyone may.
    let e = event(guests, None);
    assert_eq!(check_organizer(&e, Some(&moved), owner, &who), Ok(()));
    assert_eq!(check_organizer(&e, None, "bob@example.com", &who), Err(ShareError::NotOrganizer));
    assert_eq!(check_organizer(&e, Some(&moved), "bob@example.com", &who), Err(ShareError::NotOrganizer));
    let e = event("[]", Some("bob@example.com"));
    assert_eq!(check_organizer(&e, Some(&moved), "carol@example.com", &who), Ok(()));
    assert_eq!(check_organizer(&e, None, "carol@example.com", &who), Ok(()));
}

#[test]
fn a_meeting_made_by_someone_who_left_is_the_owners() {
    let e = event(r#"["guest@example.org"]"#, Some("bob@example.com"));
    let owner = "alice@example.com";
    let moved = UpdateEvent { start_time: Some("2027-03-01T11:00:00".into()), ..Default::default() };
    // Bob was removed (or lowered to read): Carol is the only writer left.
    let who = Organizers { owner: owner.into(), members: vec!["carol@example.com".into()] };
    assert_eq!(organizer_of(&e, &who).as_deref(), Some(owner));
    assert_eq!(check_organizer(&e, Some(&moved), owner, &who), Ok(()));
    assert_eq!(check_organizer(&e, Some(&moved), "bob@example.com", &who), Err(ShareError::NotOrganizer));
    assert_eq!(check_organizer(&e, Some(&moved), "carol@example.com", &who), Err(ShareError::NotOrganizer));
    // Back as a writer: Bob's again.
    let who = Organizers { owner: owner.into(), members: vec!["Bob@Example.com".into()] };
    assert_eq!(organizer_of(&e, &who).as_deref(), Some("bob@example.com"));
    assert_eq!(check_organizer(&e, Some(&moved), owner, &who), Err(ShareError::NotOrganizer));
    // The owner may always delete it.
    assert_eq!(check_organizer(&e, None, owner, &who), Ok(()));
}

#[test]
fn members_see_their_ids_colour_and_reminders_and_nothing_of_the_owners_mailbox() {
    let mut e = event(r#"["guest@example.org"]"#, Some("bob@example.com"));
    e.source_message_uid = Some(42);
    e.source_message_folder = Some("INBOX".into());
    e.reminder_minutes = Some(10);
    e.color = Some("green".into());
    let mut s = Shared {
        share: share("aa", "u1", "cc", Role::Write),
        calendar_id: 1,
        name: "Family".into(),
        calendar_color: "teal".into(),
        owner_name: "Alice".into(),
        organizers: Organizers { owner: "alice@example.com".into(), members: vec!["bob@example.com".into(), "carol@example.com".into()] },
    };
    s.share.member_login = "carol@example.com".into();
    let p = s.project(e.clone());
    assert_eq!(p.id, format!("share:{}:{}", s.share.id, e.id));
    assert_eq!((p.source_message_uid, p.source_message_folder.as_deref()), (None, None));
    assert_eq!((p.source.as_str(), p.color.as_deref(), p.reminder_minutes, p.calendar_id), ("shared", Some("teal"), Some(10), None));
    assert_eq!(p.calendars, vec![format!("share:{}", s.share.id)]);
    let info = p.shared.unwrap();
    assert!(info.can_edit && info.times_locked);
    assert_eq!(info.organizer.as_deref(), Some("bob@example.com"));

    s.share.role = Role::Read;
    s.share.member_color = Some("red".into());
    s.share.member_reminder = Some(-1);
    let p = s.project(e.clone());
    assert_eq!((p.source.as_str(), p.color.as_deref(), p.reminder_minutes), ("shared-readonly", Some("red"), None));
    assert!(!p.shared.as_ref().unwrap().can_edit && !p.shared.unwrap().times_locked);
    s.share.member_reminder = Some(30);
    assert_eq!(s.project(e).reminder_minutes, Some(30));
}
