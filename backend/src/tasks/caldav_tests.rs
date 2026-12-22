//! CalDAV task lists end to end against the CalDAV accounts' fake server
//! (`calendar::caldav_accounts::tests`): the Tasks switch, sync, writes with
//! If-Match and If-None-Match, the three-way merge on a 412, conflicts, and
//! detaching lists that go away.

use super::*;
use crate::calendar::caldav_accounts::tests::{fixture, serve, standard, Fake, Fixture, Mode, USER};
use crate::tasks::{create_with, delete_with, move_with, update_with, Backends};

fn todo(uid: &str, summary: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Other//Tasks//EN\r\nBEGIN:VTODO\r\nUID:{uid}\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:{summary}\r\n{extra}END:VTODO\r\nEND:VCALENDAR\r\n"
    )
}

/// The standard fake (a Work calendar and a Tasks list) with a second task
/// list and two tasks.
fn with_tasks() -> Fake {
    let mut f = standard(Mode::Basic, true);
    f.calendar("chores", "Chores", "VTODO", false);
    f.put("tasks", "milk.ics", &todo("milk@example.com", "Buy milk", "X-OTHER-APP:keep me\r\nCATEGORIES:Shop\r\nDUE;VALUE=DATE:20270310\r\n"));
    f.put("chores", "dishes.ics", &todo("dishes@example.com", "Dishes", ""));
    f
}

fn backends(f: &Fixture) -> Backends<'_> {
    Backends { caldav: Some(f.svc.as_ref()), google: None }
}

async fn on(f: &Fixture, base: &str) -> i64 {
    let id = f.add(base, crate::calendar::caldav_accounts::tests::PASSWORD).await.unwrap();
    f.svc.set_tasks(USER, id, true, true).await.unwrap();
    f.sync(id).await.unwrap();
    id
}

async fn all(f: &Fixture) -> Vec<store::TaskView> {
    db::pool::with_user_db(&f.pool, USER, |c| store::tasks(c, &store::Filter::default())).await.unwrap()
}

async fn lists(f: &Fixture) -> Vec<store::ListView> {
    db::pool::with_user_db(&f.pool, USER, store::lists).await.unwrap()
}

fn titled<'a>(tasks: &'a [store::TaskView], title: &str) -> &'a store::TaskView {
    tasks.iter().find(|t| t.title == title).unwrap_or_else(|| panic!("{title} in {tasks:?}"))
}

#[tokio::test]
async fn the_tasks_switch_finds_vtodo_lists_and_syncs_them() {
    let (base, _fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    let v = f.view(id).await;
    assert!(v.tasks.enabled);
    assert_eq!(v.tasks.status.as_deref(), Some("ok"));
    let mut names: Vec<(&str, bool, i64)> = v.tasks.lists.iter().map(|l| (l.name.as_str(), l.enabled, l.tasks)).collect();
    names.sort();
    assert_eq!(names, [("Chores", true, 1), ("Tasks", true, 1)]);
    // The event calendar is not a task list, and the task lists are not calendars.
    assert_eq!(v.calendars.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Work"]);

    let ls = lists(&f).await;
    assert!(ls.iter().any(|l| l.kind == "caldav" && l.account.as_deref() == Some("Work server") && l.features.priority));
    let tasks = all(&f).await;
    let milk = titled(&tasks, "Buy milk");
    assert_eq!((milk.due.as_deref(), milk.due_all_day), (Some("2027-03-10"), true));
}

#[tokio::test]
async fn an_account_without_task_lists_says_so() {
    let mut fake = Fake::new(Mode::Basic);
    fake.calendar("work", "Work", "VEVENT", true);
    let (base, _fake) = serve(fake).await;
    let f = fixture();
    let id = f.add(&base, crate::calendar::caldav_accounts::tests::PASSWORD).await.unwrap();
    match f.svc.set_tasks(USER, id, true, true).await {
        Err(crate::calendar::caldav_accounts::contacts::EnableError::Discovery(fail)) => assert_eq!(fail.code, codes::NO_TASKS),
        other => panic!("{other:?}"),
    }
    assert!(!f.view(id).await.tasks.enabled);
}

#[tokio::test]
async fn writes_go_to_the_server_with_preconditions_and_keep_what_others_wrote() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let _id = on(&f, &base).await;
    let b = backends(&f);
    let milk = titled(&all(&f).await, "Buy milk").clone();

    // A change: If-Match, only SUMMARY touched.
    let t = update_with(&b, &f.pool, USER, &milk.id, &Patch { title: Some("Buy oat milk".into()), ..Patch::default() }).await.unwrap();
    assert_eq!(t.title, "Buy oat milk");
    {
        let st = fake.lock().unwrap();
        let data = &st.cals["tasks"].objects["milk.ics"].data;
        assert!(data.contains("SUMMARY:Buy oat milk") && data.contains("X-OTHER-APP:keep me") && data.contains("CATEGORIES:Shop"), "{data}");
        let w = st.writes.last().unwrap();
        assert_eq!((w.0.as_str(), w.2.as_deref()), ("PUT", Some("\"1\"")));
    }

    // Ticked off.
    let t = update_with(&b, &f.pool, USER, &milk.id, &Patch { completed: Some(true), ..Patch::default() }).await.unwrap();
    assert!(t.completed && t.completed_at.is_some());
    assert!(fake.lock().unwrap().cals["tasks"].objects["milk.ics"].data.contains("STATUS:COMPLETED"));

    // A new task: If-None-Match: *, a subtask of milk.
    let list = milk.list_id;
    let p = Patch { title: Some("Ask the neighbours".into()), parent_uid: Some(Some(milk.uid.clone())), ..Patch::default() };
    let child = create_with(&b, &f.pool, USER, list, &p).await.unwrap();
    assert_eq!(child.parent_id.as_deref(), Some(milk.id.as_str()));
    {
        let st = fake.lock().unwrap();
        let w = st.writes.last().unwrap();
        assert_eq!((w.0.as_str(), w.3.as_deref()), ("PUT", Some("*")));
        assert!(st.cals["tasks"].objects.values().any(|o| o.data.contains("RELATED-TO;RELTYPE=PARENT:milk@example.com")));
    }

    // Deleted there too.
    delete_with(&b, &f.pool, USER, &child.id).await.unwrap();
    assert_eq!(fake.lock().unwrap().cals["tasks"].objects.len(), 1);
    assert!(all(&f).await.iter().all(|t| t.id != child.id));
}

#[tokio::test]
async fn a_412_applies_only_the_users_fields_or_is_a_conflict() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let _id = on(&f, &base).await;
    let b = backends(&f);
    let milk = titled(&all(&f).await, "Buy milk").clone();

    // Someone adds notes and a priority on the server; Rave does not know yet.
    fake.lock().unwrap().put("tasks", "milk.ics", &todo("milk@example.com", "Buy milk", "X-OTHER-APP:keep me\r\nDESCRIPTION:From the corner shop\r\nPRIORITY:1\r\nDUE;VALUE=DATE:20270310\r\n"));
    // The user changes the title: 412, the server's copy read, only the title applied.
    let t = update_with(&b, &f.pool, USER, &milk.id, &Patch { title: Some("Buy milk and bread".into()), ..Patch::default() }).await.unwrap();
    assert_eq!((t.title.as_str(), t.notes.as_str(), t.priority), ("Buy milk and bread", "From the corner shop", 1), "the server's fields kept");
    let data = fake.lock().unwrap().cals["tasks"].objects["milk.ics"].data.clone();
    assert!(data.contains("DESCRIPTION:From the corner shop") && data.contains("PRIORITY:1") && data.contains("SUMMARY:Buy milk and bread"));

    // Both change the title: a conflict; the server's copy is what Rave shows.
    fake.lock().unwrap().put("tasks", "milk.ics", &todo("milk@example.com", "Buy soy milk", ""));
    let r = update_with(&b, &f.pool, USER, &milk.id, &Patch { title: Some("Buy goat milk".into()), ..Patch::default() }).await;
    assert_eq!(r.unwrap_err(), TaskError::Conflict { fresh: None });
    assert_eq!(titled(&all(&f).await, "Buy soy milk").id, milk.id);
    assert!(fake.lock().unwrap().cals["tasks"].objects["milk.ics"].data.contains("SUMMARY:Buy soy milk"), "nothing overwritten");

    // The server's copy gone meanwhile: gone in Rave too.
    fake.lock().unwrap().delete("tasks", "milk.ics");
    let r = update_with(&b, &f.pool, USER, &milk.id, &Patch { notes: Some("x".into()), ..Patch::default() }).await;
    assert_eq!(r.unwrap_err(), TaskError::Gone);
    assert!(all(&f).await.iter().all(|t| t.id != milk.id));
}

#[tokio::test]
async fn read_only_lists_refuse_writes() {
    let mut fake = with_tasks();
    fake.cals.get_mut("chores").unwrap().writable = false;
    let (base, fake) = serve(fake).await;
    let f = fixture();
    let _id = on(&f, &base).await;
    let dishes = titled(&all(&f).await, "Dishes").clone();
    assert!(!dishes.can_write);
    let r = update_with(&backends(&f), &f.pool, USER, &dishes.id, &Patch { completed: Some(true), ..Patch::default() }).await;
    assert_eq!(r.unwrap_err(), TaskError::ReadOnly);
    assert!(fake.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn a_list_the_server_drops_is_kept_as_a_list_of_raves_own() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    fake.lock().unwrap().cals.remove("chores");
    f.sync(id).await.unwrap();
    let ls = lists(&f).await;
    let kept = ls.iter().find(|l| l.name == "Chores (from Work server)").expect("detached list");
    assert!(kept.detached && kept.kind == "local" && kept.can_write);
    let dishes = titled(&all(&f).await, "Dishes").clone();
    assert_eq!(dishes.list_id, kept.id);
    // It is Rave's own now: edited here, nothing sent.
    let writes = fake.lock().unwrap().writes.len();
    let t = update_with(&backends(&f), &f.pool, USER, &dishes.id, &Patch { completed: Some(true), ..Patch::default() }).await.unwrap();
    assert!(t.completed);
    assert_eq!(fake.lock().unwrap().writes.len(), writes);
    assert!(!f.view(id).await.tasks.lists.iter().any(|l| l.name == "Chores"));
}

#[tokio::test]
async fn a_server_that_is_down_or_lists_nothing_removes_nothing() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    let before = all(&f).await.len();
    fake.lock().unwrap().down = true;
    assert!(f.sync(id).await.is_err());
    assert_eq!(all(&f).await.len(), before);
    fake.lock().unwrap().down = false;
    // An empty listing while lists are known: taken as a glitch.
    let saved: Vec<_> = {
        let mut st = fake.lock().unwrap();
        let keys: Vec<String> = st.cals.iter().filter(|(_, c)| c.comp == "VTODO").map(|(k, _)| k.clone()).collect();
        keys.into_iter().map(|k| (k.clone(), st.cals.remove(&k).unwrap())).collect()
    };
    f.sync(id).await.unwrap();
    assert_eq!(all(&f).await.len(), before);
    assert!(lists(&f).await.iter().all(|l| !l.detached));
    fake.lock().unwrap().cals.extend(saved);
}

#[tokio::test]
async fn switching_off_keeps_the_tasks_unless_asked_and_never_touches_the_server() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    let chores = f.view(id).await.tasks.lists.iter().find(|l| l.name == "Chores").unwrap().id;

    // One list off, kept.
    f.svc.set_task_list(USER, id, chores, false, true).await.unwrap();
    let v = f.view(id).await;
    assert!(v.tasks.lists.iter().any(|l| l.id == chores && !l.enabled && l.tasks == 0), "listed, off, empty");
    assert!(lists(&f).await.iter().any(|l| l.name == "Chores (from Work server)"));
    assert!(titled(&all(&f).await, "Dishes").can_write);
    // On again: synced afresh (the kept copy stays as it is).
    f.svc.set_task_list(USER, id, chores, true, true).await.unwrap();
    f.sync(id).await.unwrap();
    assert_eq!(all(&f).await.iter().filter(|t| t.title == "Dishes").count(), 2);

    // Tasks off, removed from Rave: gone here, still on the server.
    f.svc.set_tasks(USER, id, false, false).await.unwrap();
    let left: Vec<String> = all(&f).await.into_iter().map(|t| t.title).collect();
    assert_eq!(left, ["Dishes"], "only the copy kept before");
    assert!(!f.view(id).await.tasks.enabled);
    let st = fake.lock().unwrap();
    assert!(st.writes.is_empty(), "nothing deleted on the server: {:?}", st.writes);
    assert_eq!(st.cals["tasks"].objects.len() + st.cals["chores"].objects.len(), 2);
}

#[tokio::test]
async fn removing_the_account_keeps_its_tasks_by_default() {
    for keep in [true, false] {
        let (base, fake) = serve(with_tasks()).await;
        let f = fixture();
        let id = on(&f, &base).await;
        db::pool::with_user_db(&f.pool, USER, move |c| crate::calendar::caldav_accounts::delete_keeping_tasks(c, id, keep)).await.unwrap();
        let names: Vec<String> = lists(&f).await.into_iter().filter(|l| l.detached).map(|l| l.name).collect();
        if keep {
            assert_eq!(names.len(), 2, "{names:?}");
            assert_eq!(all(&f).await.len(), 2);
        } else {
            assert!(names.is_empty());
            assert!(all(&f).await.is_empty());
        }
        assert!(fake.lock().unwrap().writes.is_empty());
    }
}

#[tokio::test]
async fn the_mail_link_survives_a_client_that_drops_it() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    let list = lists(&f).await.into_iter().find(|l| l.name == "Tasks" && l.kind == "caldav").unwrap().id;
    let p = Patch {
        title: Some("Answer the offer".into()),
        mail: Some(Some(vtodo::MailLink { message_id: Some("<offer@example.com>".into()), folder: Some("INBOX".into()), uid: Some(7) })),
        ..Patch::default()
    };
    let t = create_with(&backends(&f), &f.pool, USER, list, &p).await.unwrap();
    // Another app rewrites the task without Rave's property (and with an empty description).
    let name = {
        let st = fake.lock().unwrap();
        st.cals["tasks"].objects.iter().find(|(_, o)| o.data.contains("X-RAVE-MESSAGE")).unwrap().0.clone()
    };
    let uid = t.uid.clone();
    fake.lock().unwrap().put("tasks", &name, &todo(&uid, "Answer the offer today", "DESCRIPTION:\r\n"));
    f.sync(id).await.unwrap();
    let t = titled(&all(&f).await, "Answer the offer today").clone();
    let m = t.mail.expect("kept");
    assert_eq!((m.message_id.as_deref(), m.folder.as_deref(), m.uid), (Some("<offer@example.com>"), Some("INBOX"), Some(7)));
}

#[tokio::test]
async fn a_task_moves_between_a_local_list_and_a_caldav_list() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let _id = on(&f, &base).await;
    let b = backends(&f);
    let local = db::pool::with_user_db(&f.pool, USER, store::ensure_default_list).await.unwrap();
    let t = create_with(&b, &f.pool, USER, local, &Patch { title: Some("Book the venue".into()), priority: Some(1), ..Patch::default() }).await.unwrap();
    let chores = lists(&f).await.into_iter().find(|l| l.name == "Chores").unwrap().id;
    let moved = move_with(&b, &f.pool, USER, &t.id, chores, &Patch::default()).await.unwrap();
    assert_eq!((moved.list_id, moved.priority), (chores, 1));
    assert!(fake.lock().unwrap().cals["chores"].objects.values().any(|o| o.data.contains("SUMMARY:Book the venue")));
    assert!(all(&f).await.iter().all(|x| x.id != t.id), "the local copy is gone");
}

#[tokio::test]
async fn a_server_sending_too_much_is_stopped_while_reading() {
    // 120 tasks of 600 kB each (72 MB): past the fetch budget (the source
    // limit and a tenth) the sync stops asking, before it holds them all.
    let mut fake = standard(Mode::Basic, true);
    let pad = "x".repeat(600_000);
    for i in 0..120 {
        fake.put("tasks", &format!("t{i:03}.ics"), &todo(&format!("t{i}@example.com"), &format!("Task {i}"), &format!("X-PAD:{pad}\r\n")));
    }
    let (base, fake) = serve(fake).await;
    let f = fixture();
    let id = f.add(&base, crate::calendar::caldav_accounts::tests::PASSWORD).await.unwrap();
    f.svc.set_tasks(USER, id, true, true).await.unwrap();
    let _ = f.sync(id).await;
    let v = f.view(id).await;
    assert_eq!((v.tasks.status.as_deref(), v.tasks.error.as_deref()), (Some("error"), Some(codes::TOO_LARGE)));
    let asked = fake.lock().unwrap().multiget.clone();
    assert!(!asked.iter().any(|h| h.ends_with("t119.ics")), "the last ones were never fetched: {} asked", asked.len());
    assert!(all(&f).await.is_empty(), "nothing stored");
}

#[tokio::test]
async fn switching_a_list_off_and_on_again_reuses_its_kept_copy() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    let chores = f.view(id).await.tasks.lists.iter().find(|l| l.name == "Chores").unwrap().id;
    fake.lock().unwrap().put("chores", "bins.ics", &todo("bins@example.com", "Bins", ""));
    f.sync(id).await.unwrap();
    for _ in 0..3 {
        f.svc.set_task_list(USER, id, chores, false, true).await.unwrap();
        f.svc.set_task_list(USER, id, chores, true, true).await.unwrap();
        f.sync(id).await.unwrap();
    }
    f.svc.set_task_list(USER, id, chores, false, true).await.unwrap();
    let kept: Vec<_> = lists(&f).await.into_iter().filter(|l| l.detached).collect();
    assert_eq!(kept.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Chores (from Work server)"], "one copy, one name");
    let mut titles: Vec<String> = all(&f).await.into_iter().filter(|t| t.list_id == kept[0].id).map(|t| t.title).collect();
    titles.sort();
    assert_eq!(titles, ["Bins", "Dishes"], "no task twice");
}

/// Fill Rave's own lists up to the limit.
async fn fill_local_lists(f: &Fixture) {
    db::pool::with_user_db(&f.pool, USER, |c| {
        store::ensure_default_list(c)?;
        while store::create_local_list(c, "Filler", "blue")?.is_some() {}
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn with_no_room_a_dropped_list_stays_on_the_account_switched_off() {
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    fill_local_lists(&f).await;
    let saved = fake.lock().unwrap().cals.remove("chores").unwrap();
    f.sync(id).await.unwrap();
    let v = f.view(id).await;
    assert_eq!((v.tasks.status.as_deref(), v.tasks.error.as_deref()), (Some("error"), Some(codes::TOO_MANY_LISTS)));
    assert!(v.tasks.lists.iter().any(|l| l.name == "Chores" && !l.enabled && l.tasks == 1), "kept, off, with its task: {:?}", v.tasks.lists);
    assert!(!lists(&f).await.iter().any(|l| l.detached));
    // Again and again: still one list, no copies.
    f.sync(id).await.unwrap();
    assert_eq!(f.view(id).await.tasks.lists.iter().filter(|l| l.name == "Chores").count(), 1);
    assert_eq!(db::pool::with_user_db(&f.pool, USER, |c| c.query_row("SELECT COUNT(*) FROM task_lists WHERE kind = 'local'", [], |r| r.get::<_, i64>(0)).map_err(store::sql)).await.unwrap(), store::MAX_LOCAL_LISTS);

    // Room made: the next sync detaches it, and the status is clear.
    db::pool::with_user_db(&f.pool, USER, |c| c.execute("DELETE FROM task_lists WHERE id = (SELECT MAX(id) FROM task_lists WHERE name = 'Filler')", []).map_err(store::sql)).await.unwrap();
    f.sync(id).await.unwrap();
    let v = f.view(id).await;
    assert_eq!(v.tasks.status.as_deref(), Some("ok"));
    assert!(!v.tasks.lists.iter().any(|l| l.name == "Chores"));
    let kept = lists(&f).await.into_iter().find(|l| l.name == "Chores (from Work server)").expect("detached now");
    assert_eq!(titled(&all(&f).await, "Dishes").list_id, kept.id);
    fake.lock().unwrap().cals.insert("chores".into(), saved);
}

#[tokio::test]
async fn with_no_room_switching_off_keeps_the_tasks_with_the_list() {
    let (base, _fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    fill_local_lists(&f).await;
    let chores = f.view(id).await.tasks.lists.iter().find(|l| l.name == "Chores").unwrap().id;
    f.svc.set_task_list(USER, id, chores, false, true).await.unwrap();
    assert!(f.view(id).await.tasks.lists.iter().any(|l| l.id == chores && !l.enabled && l.tasks == 1));
    assert!(!lists(&f).await.iter().any(|l| l.detached));
    // On again: the same tasks, not a second copy.
    f.svc.set_task_list(USER, id, chores, true, true).await.unwrap();
    f.sync(id).await.unwrap();
    assert_eq!(all(&f).await.iter().filter(|t| t.title == "Dishes").count(), 1);
}

#[tokio::test]
async fn a_listing_cut_at_its_limit_detaches_nothing() {
    let f = fixture();
    let (first, second) = db::pool::with_user_db(&f.pool, USER, |conn| {
        let e = store::sql;
        conn.execute("INSERT INTO task_lists (kind, source_id, remote_id, name) VALUES ('caldav', 1, '/cal/zz/', 'Last')", []).map_err(e)?;
        let list = conn.last_insert_rowid();
        conn.execute("INSERT INTO tasks (id, list_id, uid, href, raw, title) VALUES ('t1', ?1, 'u1', '/cal/zz/1.ics', 'x', 'Kept')", [list]).map_err(e)?;
        let listed: Vec<store::Listed> = (0..store::MAX_LISTED)
            .map(|i| store::Listed { remote: format!("/cal/{i}/"), key: format!("/cal/{i}/"), name: format!("L{i}"), color: None, can_write: true })
            .collect();
        let applied = store::apply_listing(conn, "caldav", 1, "Server", &listed, |s| s.to_string())?;
        let still: i64 = conn.query_row("SELECT COUNT(*) FROM tasks WHERE list_id = ?1", [list], |r| r.get(0)).map_err(e)?;
        // One fewer: complete, so the list is detached.
        let again = store::apply_listing(conn, "caldav", 1, "Server", &listed[1..], |s| s.to_string())?;
        Ok(((applied.detached.len(), still), again.detached.len()))
    })
    .await
    .unwrap();
    assert_eq!(first, (0, 1), "the list past the cut stays as it is");
    assert_eq!(second, 1);
}

#[tokio::test]
async fn a_server_out_of_reach_shows_on_the_tasks_too() {
    let (base, _fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    assert_eq!(f.view(id).await.tasks.status.as_deref(), Some("ok"));
    // The server gone from its address: nothing listens there any more.
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = gone.local_addr().unwrap().port();
    drop(gone);
    let origin = format!("http://127.0.0.1:{port}");
    db::pool::with_user_db(&f.pool, USER, move |c| {
        let home: String = c.query_row("SELECT home_url FROM cal_sources WHERE id = ?1", [id], |r| r.get(0)).map_err(store::sql)?;
        let path = url::Url::parse(&home).unwrap().path().to_string();
        c.execute(
            "UPDATE cal_sources SET home_url = ?2, origins = ?3 WHERE id = ?1",
            rusqlite::params![id, format!("{origin}{path}"), serde_json::json!([origin]).to_string()],
        )
        .map_err(store::sql)
    })
    .await
    .unwrap();
    assert!(f.sync(id).await.is_err());
    let v = f.view(id).await;
    assert_eq!(v.error.as_deref(), Some(codes::CONNECT));
    assert_eq!((v.tasks.status.as_deref(), v.tasks.error.as_deref()), (Some("error"), Some(codes::CONNECT)), "not ok from the sync before");
}

#[tokio::test]
async fn a_board_move_writes_status_and_column_to_the_server_and_follows_other_apps() {
    use crate::tasks::board::{self, Spot};
    let (base, fake) = serve(with_tasks()).await;
    let f = fixture();
    let id = on(&f, &base).await;
    let b = backends(&f);
    let milk = titled(&all(&f).await, "Buy milk").clone();
    let list = milk.list_id;
    let cols = vec![
        board::ColumnInput { id: Some("todo".into()), name: String::new(), role: Some("todo".into()) },
        board::ColumnInput { id: Some("review".into()), name: "Review".into(), role: None },
        board::ColumnInput { id: Some("done".into()), name: String::new(), role: Some("done".into()) },
    ];
    let layout = board::with_columns(None, &cols).unwrap();
    db::pool::with_user_db(&f.pool, USER, move |c| board::save_layout(c, list, &layout)).await.unwrap();

    let v = board::move_card(&b, &f.pool, USER, &milk.id, "review", Spot::default()).await.unwrap();
    assert_eq!(v.cards.iter().find(|c| c.task.id == milk.id).unwrap().column, "review");
    {
        let st = fake.lock().unwrap();
        let data = &st.cals["tasks"].objects["milk.ics"].data;
        for kept in ["X-RAVE-COLUMN:review", "X-OTHER-APP:keep me", "CATEGORIES:Shop", "DUE;VALUE=DATE:20270310", "SUMMARY:Buy milk"] {
            assert!(data.contains(kept), "{kept}: {data}");
        }
        assert_eq!(st.writes.last().unwrap().2.as_deref(), Some("\"1\""), "If-Match as any write");
    }
    // Another app ticks it off (keeping the X- property): the card goes to Done at the next sync.
    let theirs = fake.lock().unwrap().cals["tasks"].objects["milk.ics"].data.replace("SUMMARY:Buy milk", "SUMMARY:Buy milk\r\nSTATUS:COMPLETED");
    fake.lock().unwrap().put("tasks", "milk.ics", &theirs);
    f.sync(id).await.unwrap();
    let v = db::pool::with_user_db(&f.pool, USER, move |c| board::load(c, list)).await.unwrap().unwrap();
    let card = v.cards.iter().find(|c| c.task.title == "Buy milk").unwrap();
    assert_eq!((card.column.as_str(), card.task.completed), ("done", true));
}
