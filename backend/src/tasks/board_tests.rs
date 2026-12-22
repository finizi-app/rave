//! Board layouts, which column a card is in, what a move writes, and moves
//! in a list of Rave's own end to end.

use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::tasks::{create_with, update_with, vtodo};

const USER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn col(id: &str, name: &str, role: Option<&str>) -> Column {
    Column { id: id.into(), name: name.into(), role: role.map(str::to_string), extra: Map::new() }
}

fn with_review() -> Board {
    Board {
        columns: vec![col("todo", "", Some("todo")), col("doing", "", Some("in_progress")), col("review", "Review", None), col("done", "", Some("done"))],
        ..Board::default()
    }
}

#[test]
fn layouts_are_read_safely_and_checked() {
    assert_eq!(Board::read(None), Board::default());
    assert_eq!(Board::read(Some("not json")), Board::default());
    assert_eq!(Board::read(Some(r#"{"format":1,"columns":[]}"#)), Board::default());
    // Bad and repeated ids dropped, a second column of one role loses it, unknown keys kept.
    let b = Board::read(Some(
        r#"{"format":1,"columns":[{"id":"a","name":"A","role":"done","wip":3},{"id":"a","name":"Again"},{"id":"b c","name":"Bad"},{"id":"d","name":"D","role":"done"}],"labels":[{"id":"bug"}]}"#,
    ));
    assert_eq!(b.columns.iter().map(|c| (c.id.as_str(), c.role.as_deref())).collect::<Vec<_>>(), [("a", Some("done")), ("d", None)]);
    assert_eq!(b.columns[0].extra.get("wip"), Some(&serde_json::json!(3)));
    assert!(b.extra.contains_key("labels"));
    let out = serde_json::to_value(&b).unwrap();
    assert_eq!((out["labels"][0]["id"].as_str(), out["columns"][0]["wip"].as_i64()), (Some("bug"), Some(3)), "kept when written back");

    assert_eq!(Board::default().check(), Ok(()));
    assert_eq!(with_review().check(), Ok(()));
    let bad = |cols: Vec<Column>| Board { columns: cols, ..Board::default() }.check().unwrap_err();
    assert_eq!(bad(vec![]), "columns");
    assert_eq!(bad((0..=MAX_COLUMNS).map(|i| col(&format!("c{i}"), "C", None)).collect()), "columns");
    assert_eq!(bad(vec![col("a", "A", None), col("a", "B", None)]), "column_id");
    assert_eq!(bad(vec![col("a", "A", Some("done")), col("b", "B", Some("done"))]), "role");
    assert_eq!(bad(vec![col("a", "A", Some("blocked"))]), "role");
    assert_eq!(bad(vec![col("a", "", None)]), "name");
    assert_eq!(bad(vec![col("a", &"n".repeat(MAX_COLUMN_NAME_CHARS + 1), None)]), "name");
    assert_eq!(bad(vec![col("a", "A\nB", None)]), "name");
}

#[test]
fn new_columns_get_ids_and_old_ones_keep_their_extras() {
    let stored = r#"{"format":1,"columns":[{"id":"todo","name":"","role":"todo","wip":2},{"id":"done","name":"","role":"done"}],"labels":[]}"#;
    let input = vec![
        ColumnInput { id: Some("todo".into()), name: " Backlog ".into(), role: Some("todo".into()) },
        ColumnInput { id: None, name: "Review".into(), role: None },
        ColumnInput { id: Some("done".into()), name: "".into(), role: Some("".into()) },
    ];
    let b = with_columns(Some(stored), &input).unwrap_err();
    assert_eq!(b, "name", "a column without a role needs a name");
    let input = vec![input[0].clone(), input[1].clone(), ColumnInput { id: Some("done".into()), name: "Shipped".into(), role: Some("done".into()) }];
    let b = with_columns(Some(stored), &input).unwrap();
    assert_eq!(b.columns[0].name, "Backlog");
    assert_eq!(b.columns[0].extra.get("wip"), Some(&serde_json::json!(2)));
    assert!(is_column_id(&b.columns[1].id) && b.columns[1].id != "todo" && b.columns[1].id != "done");
    assert!(b.extra.contains_key("labels"));
}

#[test]
fn a_card_is_in_its_status_column_unless_it_names_one_that_holds_it() {
    let b = with_review();
    let at = |held, named: Option<&str>| b.column_for(held, named, false).map(|i| b.columns[i].id.as_str());
    assert_eq!(at(Held::NeedsAction, None), Some("todo"));
    assert_eq!(at(Held::InProcess, None), Some("doing"));
    assert_eq!(at(Held::Completed, None), Some("done"));
    assert_eq!(at(Held::Cancelled, None), Some("done"), "no cancelled column: with the done ones");
    assert_eq!(at(Held::NeedsAction, Some("review")), Some("review"));
    // Done elsewhere while in Review: the status wins.
    assert_eq!(at(Held::Completed, Some("review")), Some("done"));
    assert_eq!(at(Held::InProcess, Some("review")), Some("doing"));
    assert_eq!(at(Held::NeedsAction, Some("gone")), Some("todo"), "a removed column");
    // No To do column: the first open one; no done column: done cards are not on the board.
    let b = Board { columns: vec![col("review", "Review", None), col("doing", "", Some("in_progress"))], ..Board::default() };
    assert_eq!(b.column_for(Held::NeedsAction, None, false), Some(0));
    assert_eq!(b.column_for(Held::Completed, None, false), None);
    // Google holds done or not: In progress is kept by Rave.
    let b = with_review();
    assert_eq!(b.column_for(Held::NeedsAction, Some("doing"), true), Some(1));
    assert_eq!(b.column_for(Held::Completed, Some("doing"), true), Some(3));
    assert_eq!(Held::of(Some("IN-PROCESS"), false, true), Held::NeedsAction);
    assert_eq!(Held::of(None, true, false), Held::Completed);
    assert_eq!(Held::of(Some("CANCELLED"), true, false), Held::Cancelled);
}

#[test]
fn a_move_changes_only_what_the_column_says() {
    let b = with_review();
    let p = b.move_patch(1, Held::NeedsAction, None, false);
    assert_eq!((p.status.as_deref(), p.column.clone(), p.completed), (Some("IN-PROCESS"), None, None));
    let p = b.move_patch(2, Held::InProcess, None, false);
    assert_eq!((p.status.as_deref(), p.column.clone()), (Some("NEEDS-ACTION"), Some(Some("review".into()))));
    let p = b.move_patch(3, Held::NeedsAction, Some("review"), false);
    assert_eq!((p.status.as_deref(), p.column.clone()), (Some("COMPLETED"), Some(None)));
    // Already there in status terms: nothing written (a done time stays).
    assert!(b.move_patch(3, Held::Completed, None, false).is_empty());
    assert!(b.move_patch(0, Held::NeedsAction, None, false).is_empty());
    // Google: done or not, nothing else.
    let p = b.move_patch(2, Held::NeedsAction, None, true);
    assert!(p.is_empty());
    let p = b.move_patch(3, Held::NeedsAction, Some("review"), true);
    assert_eq!((p.completed, p.status.clone(), p.column.clone()), (Some(true), None, None));
}

#[test]
fn cards_sort_by_key_then_id_then_the_lists_order() {
    let b = Board::default();
    let f = |id: &str, key: &str| Fact { id: id.into(), held: Held::NeedsAction, named: None, key: key.into(), archived: false };
    let facts = vec![f("p", ""), f("z", "a1"), f("y", "a1"), f("q", ""), f("x", "a0"), f("bad", "\u{1}")];
    let cols = arrange(&b, &facts, false);
    let ids: Vec<&str> = cols[0].iter().map(|&i| facts[i].id.as_str()).collect();
    assert_eq!(ids, ["x", "y", "z", "p", "q", "bad"]);
    assert!(cols[1].is_empty() && cols[2].is_empty());
}

fn pool() -> (tempfile::TempDir, Arc<db::pool::DbPoolManager>) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let pool = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    (tmp, pool)
}

fn none() -> Backends<'static> {
    Backends { caldav: None, google: None }
}

fn column_of<'a>(v: &'a BoardView, id: &str) -> Vec<&'a str> {
    v.cards.iter().filter(|c| c.column == id && !c.archived).map(|c| c.task.title.as_str()).collect()
}

#[tokio::test]
async fn cards_move_between_and_within_columns_of_a_local_list() {
    let (_tmp, pool) = pool();
    let b = none();
    let list = db::pool::with_user_db(&pool, USER, store::ensure_default_list).await.unwrap();
    let mut ids = Vec::new();
    // Due on three days: the list's own order, which unmoved cards follow.
    for (i, t) in ["One", "Two", "Three"].into_iter().enumerate() {
        let due = vtodo::DueInput { value: format!("2027-01-0{}", i + 1), all_day: true, zone: None };
        let p = Patch { title: Some(t.into()), notes: Some(format!("Notes of {t}")), due: Some(Some(due)), ..Patch::default() };
        ids.push(create_with(&b, &pool, USER, list, &p).await.unwrap().id);
    }
    let layout = with_review();
    db::pool::with_user_db(&pool, USER, move |c| save_layout(c, list, &layout)).await.unwrap();
    let load_board = || {
        let pool = Arc::clone(&pool);
        async move { db::pool::with_user_db(&pool, USER, move |c| load(c, list)).await.unwrap().unwrap() }
    };
    let v = load_board().await;
    assert!(!v.default);
    assert_eq!(column_of(&v, "todo"), ["One", "Two", "Three"]);

    // To Review: NEEDS-ACTION and X-RAVE-COLUMN in the VTODO.
    let v = move_card(&b, &pool, USER, &ids[2], "review", Spot::default()).await.unwrap();
    assert_eq!(column_of(&v, "review"), ["Three"]);
    let raw = |id: String| {
        let pool = Arc::clone(&pool);
        async move { db::pool::with_user_db(&pool, USER, move |c| store::stored(c, &id)).await.unwrap().unwrap().raw }
    };
    let r = raw(ids[2].clone()).await;
    assert!(r.contains("X-RAVE-COLUMN:review") && r.contains("STATUS:NEEDS-ACTION") && r.contains("DESCRIPTION:Notes of Three"), "{r}");
    // In progress, then Two above it; Done ticks One off.
    move_card(&b, &pool, USER, &ids[0], "doing", Spot::default()).await.unwrap();
    let v = move_card(&b, &pool, USER, &ids[1], "doing", Spot { after: None, before: Some(ids[0].clone()) }).await.unwrap();
    assert_eq!(column_of(&v, "doing"), ["Two", "One"]);
    assert!(raw(ids[1].clone()).await.contains("STATUS:IN-PROCESS"));
    let v = move_card(&b, &pool, USER, &ids[0], "done", Spot::default()).await.unwrap();
    let one = v.cards.iter().find(|c| c.task.id == ids[0]).unwrap();
    assert!(one.task.completed && one.task.completed_at.is_some() && one.column == "done");
    // Within a column: Three to the top of Review, then below nothing (the bottom).
    let v = move_card(&b, &pool, USER, &ids[1], "review", Spot { after: Some(ids[2].clone()), before: None }).await.unwrap();
    assert_eq!(column_of(&v, "review"), ["Three", "Two"]);
    let v = move_card(&b, &pool, USER, &ids[1], "review", Spot { after: None, before: Some(ids[2].clone()) }).await.unwrap();
    assert_eq!(column_of(&v, "review"), ["Two", "Three"]);

    // Ticked open again in the list view: back to the column it names (Review) — One named none: To do.
    update_with(&b, &pool, USER, &ids[0], &Patch { completed: Some(false), ..Patch::default() }).await.unwrap();
    let v = load_board().await;
    assert_eq!(column_of(&v, "todo"), ["One"]);
    // Done in the list view while in Review: Done on the board.
    update_with(&b, &pool, USER, &ids[2], &Patch { completed: Some(true), ..Patch::default() }).await.unwrap();
    let v = load_board().await;
    assert_eq!(column_of(&v, "done"), ["Three"]);

    // Archived: off the board, still a task; a move brings it back.
    let id = ids[2].clone();
    db::pool::with_user_db(&pool, USER, move |c| set_archived(c, &id, true)).await.unwrap();
    let v = load_board().await;
    assert!(column_of(&v, "done").is_empty() && v.cards.iter().any(|c| c.archived));
    let v = move_card(&b, &pool, USER, &ids[2], "todo", Spot::default()).await.unwrap();
    assert_eq!(column_of(&v, "todo"), ["One", "Three"]);
    assert!(!raw(ids[2].clone()).await.contains("X-RAVE-COLUMN"), "a column with a role needs no X-RAVE-COLUMN");

    // Refused: an unknown column, a read-only list.
    assert!(matches!(move_card(&b, &pool, USER, &ids[0], "nowhere", Spot::default()).await, Err(TaskError::Invalid(_))));
    db::pool::with_user_db(&pool, USER, move |c| c.execute("UPDATE task_lists SET can_write = 0 WHERE id = ?1", [list]).map_err(store::sql)).await.unwrap();
    assert_eq!(move_card(&b, &pool, USER, &ids[0], "doing", Spot::default()).await.unwrap_err(), TaskError::ReadOnly);
}
