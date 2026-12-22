//! Relay senders: addresses that mail on behalf of several people.
//!
//! Services such as GitHub or LinkedIn send everyone's notifications from one
//! address with the person's name as the display name ("Derek Battams
//! <notifications@github.com>"). The browser knows the common ones
//! (`frontend/src/lib/relaySenders.ts`); this finds the rest in the user's own
//! mail: an address seen with at least [`MIN_NAMES`] clearly different display
//! names (no word in common, after the "(via ...)" style suffixes are taken
//! off), so one person's "Anna Berg", "Anna" and "A. Berg" never count.
//!
//! - `GET /api/relay-senders`: `{ "addresses": [...] }`, lower case. Worked out
//!   from the message index (one grouped scan) and kept [`CACHE_TTL`] per user
//!   in memory, so the list's circles ask for it once and it costs nothing
//!   after. No other server is asked, so the demo has it too.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use rusqlite::Connection;

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;

/// Clearly different display names an address needs to count as a relay.
pub const MIN_NAMES: usize = 3;
/// How long a user's answer is kept.
const CACHE_TTL: Duration = Duration::from_secs(3600);
/// Most addresses answered (the most-named first).
const MAX_ADDRESSES: usize = 2000;
/// Users kept in the cache before expired answers are dropped.
const CACHE_PRUNE_AT: usize = 256;

/// Per user: when the answer expires, and the answer.
type Cache = Mutex<HashMap<String, (Instant, Arc<Vec<String>>)>>;
/// Per user: the scan under way (one at a time).
type Flights = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

/// How long a failed scan's empty answer is kept, so a failing scan is not
/// run again at every request.
const FAILURE_TTL: Duration = Duration::from_secs(120);

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn flights() -> &'static Flights {
    static FLIGHTS: OnceLock<Flights> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached(user_hash: &str) -> Option<Arc<Vec<String>>> {
    let cache = cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.get(user_hash).filter(|(until, _)| Instant::now() < *until).map(|(_, a)| Arc::clone(a))
}

/// Forget a user's answer (their data deleted).
pub fn forget(user_hash: &str) {
    cache().lock().unwrap_or_else(|e| e.into_inner()).remove(user_hash);
    flights().lock().unwrap_or_else(|e| e.into_inner()).remove(user_hash);
}

/// The most characters of a display name looked at: a header can carry a
/// name of any length, and the suffixes are short.
const MAX_NAME_CHARS: usize = 200;
/// Most suffixes taken off one name.
const MAX_STRIPS: usize = 8;

/// The last byte index where `needle` (ASCII) starts in `hay`, compared
/// ASCII-case-insensitively on `hay` itself: its ends are ASCII bytes, so
/// always char boundaries of `hay` (lower-casing first can change lengths:
/// "İ" lower-cases to two chars, "K" (Kelvin) to one byte fewer).
fn rfind_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    if n.len() > h.len() {
        return None;
    }
    (0..=h.len() - n.len()).rev().find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

/// `s` cut to at most `max` characters.
fn clip(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// The name without the relay's own additions: a trailing "(...)" or "[...]"
/// ("Derek Battams (Google Docs)"), a trailing " via ..." ("Peter Meiser via
/// LinkedIn", "'Anna' via Group") and surrounding quotes. A trailing "[bot]"
/// or "(bot)" stays (see [`is_bot`]). Only the first [`MAX_NAME_CHARS`]
/// characters count, and at most [`MAX_STRIPS`] rounds are made.
pub fn strip_relay_suffix(name: &str) -> String {
    let mut s = clip(name.trim(), MAX_NAME_CHARS).trim();
    for _ in 0..MAX_STRIPS {
        let before = s;
        if is_bot(s) {
            return s.to_string();
        }
        if let Some(close) = s.chars().last().filter(|c| *c == ')' || *c == ']') {
            let open = if close == ')' { '(' } else { '[' };
            if let Some(i) = s.rfind(open).filter(|i| *i > 0) {
                s = s[..i].trim_end();
            }
        }
        if let Some(i) = rfind_ascii_ci(s, " via ").filter(|i| *i > 0) {
            s = s[..i].trim_end();
        }
        let t = s.trim();
        let quoted = t.len() >= 2
            && ((t.starts_with('\'') && t.ends_with('\'')) || (t.starts_with('"') && t.ends_with('"')));
        s = if quoted { t[1..t.len() - 1].trim() } else { t };
        if s == before {
            break;
        }
    }
    s.to_string()
}

/// "dependabot[bot]", "Renovate (bot)": no person.
fn is_bot(name: &str) -> bool {
    let lower = name.trim_end().to_lowercase();
    lower.ends_with("[bot]") || lower.ends_with("(bot)")
}

/// The words of a display name that tell people apart: letters and digits,
/// two or more, lower case. None for a name that is no person's (empty, an
/// address, the address's own local part).
fn name_words(name: &str, address: &str) -> Option<HashSet<String>> {
    // One odd name never fails the whole scan.
    std::panic::catch_unwind(|| words_of(name, address)).unwrap_or(None)
}

fn words_of(name: &str, address: &str) -> Option<HashSet<String>> {
    let name = strip_relay_suffix(name);
    if name.is_empty() || name.contains('@') || is_bot(&name) {
        return None;
    }
    let local = address.split('@').next().unwrap_or("");
    if name.eq_ignore_ascii_case(local) {
        return None;
    }
    let words: HashSet<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect();
    (!words.is_empty()).then_some(words)
}

/// How many of `names` share no word with each other (counted greedily, in
/// the order given, stopping at `enough`).
fn distinct_people<'a>(address: &str, names: impl IntoIterator<Item = &'a str>, enough: usize) -> usize {
    let mut kept: Vec<HashSet<String>> = Vec::new();
    for name in names {
        let Some(words) = name_words(name, address) else { continue };
        if kept.iter().all(|k| k.is_disjoint(&words)) {
            kept.push(words);
            if kept.len() >= enough {
                break;
            }
        }
    }
    kept.len()
}

/// The relay addresses among `(address, display name)` pairs.
pub fn relay_addresses<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let mut by_address: BTreeMap<String, Vec<&'a str>> = BTreeMap::new();
    for (address, name) in pairs {
        let address = address.trim().to_lowercase();
        if address.contains('@') && !name.trim().is_empty() {
            by_address.entry(address).or_default().push(name);
        }
    }
    let mut found: Vec<(usize, String)> = by_address
        .into_iter()
        .filter(|(_, names)| names.len() >= MIN_NAMES)
        .filter_map(|(address, mut names)| {
            names.sort_unstable();
            names.dedup();
            let n = names.len();
            (distinct_people(&address, names, MIN_NAMES) >= MIN_NAMES).then_some((n, address))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().take(MAX_ADDRESSES).map(|(_, a)| a).collect()
}

/// The relay addresses in the user's mail (every folder but junk and trash:
/// spam must not make an address a relay).
pub fn find_relay_addresses(conn: &Connection) -> Result<Vec<String>, String> {
    let folders: Vec<String> = {
        let mut st = conn.prepare("SELECT DISTINCT folder FROM messages").map_err(|e| format!("Failed to read folders: {e}"))?;
        st.query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("Failed to read folders: {e}"))?
            .collect::<Result<_, _>>()
            .map_err(|e| format!("Failed to read folders: {e}"))?
    };
    let ignored: Vec<String> =
        folders.into_iter().filter(|f| db::folders::mail_direction(conn, f) == db::contacts::MailDirection::Ignored).collect();
    let marks = vec!["?"; ignored.len()].join(", ");
    let mut stmt = conn
        .prepare(&format!(
            "SELECT lower(from_address), trim(from_name) FROM messages
             WHERE from_address <> '' AND from_name <> '' AND folder NOT IN ({marks})
             GROUP BY lower(from_address), lower(trim(from_name))",
        ))
        .map_err(|e| format!("Failed to prepare relay senders query: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(ignored.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| format!("Failed to query relay senders: {e}"))?;
    let mut pairs = Vec::new();
    for row in rows {
        pairs.push(row.map_err(|e| format!("Failed to read relay sender row: {e}"))?);
    }
    Ok(relay_addresses(pairs.iter().map(|(a, n)| (a.as_str(), n.as_str()))))
}

/// `GET /api/relay-senders`
pub async fn list(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let addresses = match cached(&session.user_hash) {
        Some(a) => a,
        None => {
            // One scan per user at a time: the others wait for its answer.
            let flight = {
                let mut flights = flights().lock().unwrap_or_else(|e| e.into_inner());
                if flights.len() >= CACHE_PRUNE_AT {
                    flights.retain(|_, f| Arc::strong_count(f) > 1);
                }
                Arc::clone(flights.entry(session.user_hash.clone()).or_default())
            };
            let _scan = flight.lock().await;
            match cached(&session.user_hash) {
                Some(a) => a,
                None => {
                    let (found, ttl) = match db::pool::with_user_db(&db_pool_manager, &session.user_hash, find_relay_addresses).await {
                        Ok(found) => (Arc::new(found), CACHE_TTL),
                        Err(e) => {
                            tracing::warn!(error = %e, "Finding relay senders failed");
                            (Arc::new(Vec::new()), FAILURE_TTL)
                        }
                    };
                    let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
                    if cache.len() >= CACHE_PRUNE_AT {
                        let now = Instant::now();
                        cache.retain(|_, (until, _)| now < *until);
                    }
                    cache.insert(session.user_hash.clone(), (Instant::now() + ttl, Arc::clone(&found)));
                    found
                }
            }
        }
    };
    let mut res = Json(serde_json::json!({ "addresses": *addresses })).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(res)
}


/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::get;

    Routes::new()
        .route("/relay-senders", get(list))
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::pool::open_test_db;
    use rusqlite::params;

    #[test]
    fn suffixes_come_off() {
        assert_eq!(strip_relay_suffix("Derek Battams (via Google Docs)"), "Derek Battams");
        assert_eq!(strip_relay_suffix("Derek Battams (Google Docs)"), "Derek Battams");
        assert_eq!(strip_relay_suffix("Peter Meiser via LinkedIn"), "Peter Meiser");
        assert_eq!(strip_relay_suffix("'Anna Berg' via Friends"), "Anna Berg");
        assert_eq!(strip_relay_suffix("Y. Vos [Jira]"), "Y. Vos");
        assert_eq!(strip_relay_suffix("GitHub"), "GitHub");
        assert_eq!(strip_relay_suffix("dependabot[bot]"), "dependabot[bot]");
        assert_eq!(strip_relay_suffix("(only brackets)"), "(only brackets)");
    }

    #[test]
    fn names_that_change_length_when_lower_cased_do_not_panic_or_cut_wrongly() {
        // The Kelvin sign lower-cases to a one-byte "k"; "İ" to two chars.
        assert_eq!(strip_relay_suffix("\u{212A}\u{212A} via x"), "\u{212A}\u{212A}");
        assert_eq!(strip_relay_suffix("İİİ Anna via X"), "İİİ Anna");
        assert_eq!(strip_relay_suffix("Anna VIA Group"), "Anna");
        assert_eq!(strip_relay_suffix("Ånge Öst (Ärende)"), "Ånge Öst");
        let pairs = [("x@example.com", "\u{212A}\u{212A} via x"), ("x@example.com", "İİİ Anna via X"), ("x@example.com", "Peter Meiser")];
        assert_eq!(relay_addresses(pairs), vec!["x@example.com"]);
    }

    #[test]
    fn long_names_are_clipped_and_quick() {
        let spaces = format!("A{}B", " ".repeat(50_000));
        let nested = format!("Anna{}", " (x)".repeat(20_000));
        let vias = format!("Anna{}", " via x".repeat(20_000));
        let started = std::time::Instant::now();
        for name in [&spaces, &nested, &vias] {
            assert!(strip_relay_suffix(name).chars().count() <= MAX_NAME_CHARS);
        }
        assert_eq!(strip_relay_suffix(&spaces), "A");
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn three_different_people_make_a_relay() {
        let pairs = [
            ("notifications@github.com", "Derek Battams"),
            ("notifications@github.com", "Peter Meiser"),
            ("Notifications@GitHub.com", "Y. Vos"),
            ("notifications@github.com", "Derek Battams"),
        ];
        assert_eq!(relay_addresses(pairs), vec!["notifications@github.com"]);
    }

    #[test]
    fn one_persons_spellings_do_not() {
        let pairs = [
            ("anna@example.com", "Anna Berg"),
            ("anna@example.com", "anna berg"),
            ("anna@example.com", "Anna"),
            ("anna@example.com", "A. Berg"),
            ("anna@example.com", "Berg, Anna"),
            ("anna@example.com", "anna"),
            ("anna@example.com", "anna@example.com"),
        ];
        assert!(relay_addresses(pairs).is_empty());
    }

    #[test]
    fn shared_suffixes_do_not_join_people() {
        let pairs = [
            ("comments-noreply@docs.example.com", "Derek Battams (via Docs)"),
            ("comments-noreply@docs.example.com", "Peter Meiser (via Docs)"),
            ("comments-noreply@docs.example.com", "Y. Vos (via Docs)"),
        ];
        assert_eq!(relay_addresses(pairs), vec!["comments-noreply@docs.example.com"]);
    }

    #[test]
    fn bots_are_not_people() {
        let pairs = [
            ("noreply@ci.example.com", "dependabot[bot]"),
            ("noreply@ci.example.com", "renovate[bot]"),
            ("noreply@ci.example.com", "Derek Battams"),
            ("noreply@ci.example.com", "Peter Meiser"),
        ];
        assert!(relay_addresses(pairs).is_empty());
    }

    #[test]
    fn two_names_are_not_enough() {
        let pairs = [("x@example.com", "Derek Battams"), ("x@example.com", "Peter Meiser")];
        assert!(relay_addresses(pairs).is_empty());
    }

    #[test]
    fn found_in_the_message_index() {
        let conn = open_test_db();
        conn.execute("INSERT OR IGNORE INTO folders (name) VALUES ('INBOX')", []).unwrap();
        let rows = [
            ("notifications@github.com", "Derek Battams"),
            ("notifications@github.com", "Peter Meiser"),
            ("notifications@github.com", "Y. Vos"),
            ("anna@example.com", "Anna Berg"),
            ("anna@example.com", "Anna"),
            ("anna@example.com", "ANNA BERG"),
        ];
        for (uid, (address, name)) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO messages (uid, folder, subject, from_address, from_name, to_addresses, date, flags, size, has_attachments, snippet, date_epoch)
                 VALUES (?1, 'INBOX', 's', ?2, ?3, '[]', '2024-01-01', '', 1, 0, '', ?1)",
                params![uid as i64 + 1, address, name],
            )
            .unwrap();
        }
        assert_eq!(find_relay_addresses(&conn).unwrap(), vec!["notifications@github.com"]);

        // Spam from one address under many names makes no relay.
        conn.execute("INSERT OR IGNORE INTO folders (name, flags) VALUES ('Junk', '\\Junk')", []).unwrap();
        for (uid, name) in ["Derek Battams", "Peter Meiser", "Y. Vos"].iter().enumerate() {
            conn.execute(
                "INSERT INTO messages (uid, folder, subject, from_address, from_name, to_addresses, date, flags, size, has_attachments, snippet, date_epoch)
                 VALUES (?1, 'Junk', 's', 'spam@example.com', ?2, '[]', '2024-01-01', '', 1, 0, '', ?1)",
                params![uid as i64 + 1, name],
            )
            .unwrap();
        }
        assert_eq!(find_relay_addresses(&conn).unwrap(), vec!["notifications@github.com"]);
    }
}
