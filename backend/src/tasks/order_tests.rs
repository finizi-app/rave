use super::*;

fn between(a: Option<&str>, b: Option<&str>) -> String {
    key_between(a, b).unwrap()
}

#[test]
fn keys_match_the_reference_implementation() {
    // Values from rocicorp/fractional-indexing's own tests.
    for (a, b, want) in [
        (None, None, "a0"),
        (None, Some("a0"), "Zz"),
        (None, Some("Zz"), "Zy"),
        (Some("a0"), None, "a1"),
        (Some("a1"), None, "a2"),
        (Some("a0"), Some("a1"), "a0V"),
        (Some("a1"), Some("a2"), "a1V"),
        (Some("a0V"), Some("a1"), "a0l"),
        (Some("Zz"), Some("a0"), "ZzV"),
        (Some("Zz"), Some("a1"), "a0"),
        (None, Some("Y00"), "Xzzz"),
        (Some("bzz"), None, "c000"),
        (Some("a0"), Some("a0V"), "a0G"),
        (Some("a0"), Some("a0G"), "a08"),
        (Some("b125"), Some("b129"), "b127"),
        (Some("a0"), Some("a1V"), "a1"),
        (Some("Zz"), Some("a01"), "a0"),
        (None, Some("a0V"), "a0"),
        (None, Some("b999"), "b99"),
    ] {
        assert_eq!(between(a, b), want, "{a:?} {b:?}");
    }
    for (a, b) in [(Some("a00"), None), (Some("a0"), Some("a0")), (Some("a1"), Some("a0")), (Some("a0"), Some("a0x!")), (Some(""), None), (Some("0"), None)] {
        assert_eq!(key_between(a, b), Err(KeyError), "{a:?} {b:?}");
    }
    assert!(is_valid("a0V") && !is_valid("a0V0") && !is_valid("a") && !is_valid("") && !is_valid("a0 "));
    assert!(sorts("any key!") && !sorts("") && !sorts(&"a".repeat(51)) && !sorts("tab\there"));
}

#[test]
fn n_keys_are_ordered_and_short() {
    for (a, b) in [(None, None), (Some("a0"), None), (None, Some("a0")), (Some("a0"), Some("a1"))] {
        let ks = keys_between(a, b, 100).unwrap();
        assert_eq!(ks.len(), 100);
        assert!(ks.windows(2).all(|w| w[0] < w[1]), "{ks:?}");
        assert!(a.is_none_or(|a| a < ks[0].as_str()) && b.is_none_or(|b| ks[99].as_str() < b));
        assert!(ks.iter().all(|k| k.len() <= 6), "{ks:?}");
    }
}

/// A column as the board shows it: by key (then id), unkeyed ones after in
/// their own order.
fn sorted(col: &[(String, String)]) -> Vec<(String, String)> {
    let mut keyed: Vec<_> = col.iter().filter(|(_, k)| sorts(k)).cloned().collect();
    keyed.sort_by(|a, b| a.1.as_bytes().cmp(b.1.as_bytes()).then_with(|| a.0.cmp(&b.0)));
    keyed.extend(col.iter().filter(|(_, k)| !sorts(k)).cloned());
    keyed
}

/// Put `moved` at `index` and return the column as shown afterwards.
fn put(col: &[(String, String)], index: usize, moved: &str) -> Vec<(String, String)> {
    let writes = place(col, index, moved);
    assert!(writes.iter().any(|(id, _)| id == moved), "the moved card gets a key");
    let mut next: Vec<(String, String)> = col.to_vec();
    next.push((moved.to_string(), String::new()));
    for (id, key) in writes {
        assert!(is_valid(&key), "{key}");
        next.iter_mut().find(|(i, _)| *i == id).unwrap().1 = key;
    }
    sorted(&next)
}

fn ids(col: &[(String, String)]) -> Vec<&str> {
    col.iter().map(|(i, _)| i.as_str()).collect()
}

fn card(id: &str, key: &str) -> (String, String) {
    (id.to_string(), key.to_string())
}

#[test]
fn a_move_writes_one_key_where_it_can() {
    assert_eq!(place(&[], 0, "m"), vec![card("m", "a0")]);
    let col = vec![card("a", "a0"), card("b", "a1")];
    assert_eq!(place(&col, 1, "m"), vec![card("m", "a0V")]);
    assert_eq!(place(&col, 0, "m"), vec![card("m", "Zz")]);
    assert_eq!(place(&col, 2, "m"), vec![card("m", "a2")]);
    assert_eq!(place(&col, 99, "m"), vec![card("m", "a2")], "past the end: the bottom");
}

#[test]
fn unkeyed_cards_get_keys_only_above_the_drop() {
    let col = vec![card("a", "a0"), card("x", ""), card("y", ""), card("z", "")];
    // Right after the keyed ones: one key, the unkeyed stay after it.
    assert_eq!(place(&col, 1, "m"), vec![card("m", "a1")]);
    // Between y and z: x and y get keys first, z stays unkeyed.
    let shown = put(&col, 3, "m");
    assert_eq!(ids(&shown), ["a", "x", "y", "m", "z"]);
    assert_eq!(shown[4].1, "", "below the drop: untouched");
    // A column with no keys at all, to the top.
    let bare = vec![card("x", ""), card("y", "")];
    assert_eq!(ids(&put(&bare, 0, "m")), ["m", "x", "y"]);
}

#[test]
fn ties_and_crowded_gaps_are_respaced_nearby() {
    // Two cards with one key (two people dropped into the same gap at once).
    let col = vec![card("a", "a0"), card("b", "a0"), card("c", "a1")];
    let shown = put(&col, 1, "m");
    assert_eq!(ids(&shown), ["a", "m", "b", "c"]);
    // Always into the same gap: keys stay within the cap, order holds, and
    // a respace touches only the cards near the gap.
    let mut col = vec![card("first", "a0"), card("last", "a1")];
    let mut respaced = 0;
    for i in 0..400 {
        let id = format!("n{i:03}");
        let writes = place(&col, 1, &id).len();
        assert!(writes <= 2 * RESPACE_EACH_SIDE + 1, "{writes}");
        respaced += usize::from(writes > 1);
        col = put(&col, 1, &id);
        assert_eq!(col[1].0, id);
        assert!(col.iter().all(|(_, k)| k.len() <= MAX_KEY_LEN));
    }
    assert!(respaced > 0, "the cap was reached");
    assert_eq!((col[0].0.as_str(), col[col.len() - 1].0.as_str()), ("first", "last"));
}

#[test]
fn moves_anywhere_keep_a_consistent_order() {
    // A small deterministic shuffle: every move lands where it was dropped.
    let mut col: Vec<(String, String)> = (0..12).map(|i| card(&format!("c{i:02}"), "")).collect();
    let mut seed: u64 = 7;
    for _ in 0..300 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let from = (seed >> 33) as usize % col.len();
        let moved = col.remove(from).0;
        let to = (seed >> 13) as usize % (col.len() + 1);
        let before = ids(&col).iter().map(|s| s.to_string()).collect::<Vec<_>>();
        col = put(&col, to, &moved);
        let mut want = before;
        want.insert(to, moved.clone());
        assert_eq!(ids(&col), want);
    }
}
