//! How far the INBOX's new mail has been handled (filter rules, vacation
//! reply, webhooks, push notification), kept in `user_meta` so a restart in
//! the middle does not skip it.
//!
//! The sync worker used to compare the INBOX before and after one sync cycle
//! only, so mail that a cycle brought in just before Rave stopped (or whose
//! processing a restart cut short) was never handled. The mark moves forward
//! after each chunk of mail handled (`idle::NEW_MAIL_CHUNK`): a crash or the
//! worker's time limit means handling at most that chunk again (vacation
//! replies are deduplicated) rather than skipping mail or repeating the
//! whole batch.

use dashmap::DashMap;
use rusqlite::{params, Connection, OptionalExtension};

const KEY: &str = "new_mail_processed";

/// Mail left unhandled from before the cycle, in UIDs: more than this (a
/// database restored from a backup, Rave off for weeks) is not answered or
/// notified; only what the cycle itself brought is.
const BACKLOG_MAX: u32 = 1000;

/// Users whose new mail is being processed right now: a second cycle waits
/// for the next turn instead of handling the same mail at the same time.
static IN_FLIGHT: std::sync::LazyLock<DashMap<String, ()>> = std::sync::LazyLock::new(DashMap::new);

/// The INBOX UIDVALIDITY and the highest UID handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark {
    pub uid_validity: u32,
    pub uid: u32,
}

pub(crate) fn load(conn: &Connection) -> Result<Option<Mark>, String> {
    let value: Option<String> = conn
        .query_row("SELECT value FROM user_meta WHERE key = ?1", [KEY], |r| r.get(0))
        .optional()
        .map_err(|e| format!("Failed to read the new-mail mark: {e}"))?;
    Ok(value.and_then(|v| {
        let (uv, uid) = v.split_once(':')?;
        Some(Mark { uid_validity: uv.parse().ok()?, uid: uid.parse().ok()? })
    }))
}

pub(crate) fn store(conn: &Connection, mark: Mark) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO user_meta (key, value) VALUES (?1, ?2)",
        params![KEY, format!("{}:{}", mark.uid_validity, mark.uid)],
    )
    .map(|_| ())
    .map_err(|e| format!("Failed to save the new-mail mark: {e}"))
}

/// Moves the mark forward to `uid` (never back), for the INBOX as it is now.
pub(crate) fn advance(conn: &Connection, uid_validity: u32, uid: u32) -> Result<(), String> {
    match load(conn)? {
        Some(m) if m.uid_validity == uid_validity && m.uid >= uid => Ok(()),
        _ => store(conn, Mark { uid_validity, uid }),
    }
}

/// What to do after a sync cycle, given the stored mark, the INBOX now and
/// its highest UID before the cycle (used when there is no mark yet).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Nothing new.
    Nothing,
    /// Handle the INBOX mail above this UID.
    ProcessAfter(u32),
    /// The INBOX was recreated (UIDVALIDITY changed): its mail is not new;
    /// start counting from here.
    Rebase(Mark),
}

pub(crate) fn next(mark: Option<Mark>, uid_validity: u32, max_uid: u32, max_uid_before: u32) -> Next {
    // The INBOX is not known (yet, or for a moment): nothing to compare with.
    if uid_validity == 0 {
        return Next::Nothing;
    }
    let after = match mark {
        // First cycle since this was introduced: as before, what this cycle brought.
        None => max_uid_before,
        Some(m) if m.uid_validity != uid_validity => {
            return Next::Rebase(Mark { uid_validity, uid: max_uid });
        }
        Some(m) if max_uid_before > m.uid.saturating_add(BACKLOG_MAX) => max_uid_before,
        Some(m) => m.uid,
    };
    if max_uid > after {
        Next::ProcessAfter(after)
    } else {
        Next::Nothing
    }
}

/// Held while a user's new mail is processed; `None` when it already is.
pub(crate) struct InFlight(String);

impl InFlight {
    pub(crate) fn try_start(user_hash: &str) -> Option<Self> {
        match IN_FLIGHT.entry(user_hash.to_string()) {
            dashmap::mapref::entry::Entry::Occupied(_) => None,
            dashmap::mapref::entry::Entry::Vacant(v) => {
                v.insert(());
                Some(InFlight(user_hash.to_string()))
            }
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.remove(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE user_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)").unwrap();
        c
    }

    #[test]
    fn without_a_mark_the_mail_this_cycle_brought_is_new() {
        assert_eq!(next(None, 7, 10, 8), Next::ProcessAfter(8));
        assert_eq!(next(None, 7, 8, 8), Next::Nothing);
        // The INBOX's first load: everything, as before.
        assert_eq!(next(None, 7, 5, 0), Next::ProcessAfter(0));
    }

    #[test]
    fn mail_a_restart_left_unhandled_is_handled_on_the_next_cycle() {
        // Handled up to 5; the cycle before the restart brought 6..=9.
        let mark = Some(Mark { uid_validity: 7, uid: 5 });
        assert_eq!(next(mark, 7, 9, 9), Next::ProcessAfter(5));
    }

    #[test]
    fn a_large_backlog_is_not_answered() {
        // A database restored from an old backup: only this cycle's mail.
        let mark = Some(Mark { uid_validity: 7, uid: 100 });
        assert_eq!(next(mark, 7, 5_010, 5_000), Next::ProcessAfter(5_000));
    }

    #[test]
    fn a_recreated_inbox_is_not_new_mail() {
        let mark = Some(Mark { uid_validity: 7, uid: 500 });
        assert_eq!(next(mark, 8, 40, 0), Next::Rebase(Mark { uid_validity: 8, uid: 40 }));
        // An INBOX missing for a moment does not reset the mark.
        assert_eq!(next(Some(Mark { uid_validity: 7, uid: 500 }), 0, 0, 0), Next::Nothing);
    }

    #[test]
    fn the_mark_only_moves_forward() {
        let c = conn();
        assert_eq!(load(&c).unwrap(), None);
        advance(&c, 7, 10).unwrap();
        advance(&c, 7, 4).unwrap();
        assert_eq!(load(&c).unwrap(), Some(Mark { uid_validity: 7, uid: 10 }));
        // A new UIDVALIDITY replaces it.
        advance(&c, 8, 3).unwrap();
        assert_eq!(load(&c).unwrap(), Some(Mark { uid_validity: 8, uid: 3 }));
    }

    #[test]
    fn one_processing_per_user_at_a_time() {
        let a = InFlight::try_start("nm-mark-u1").unwrap();
        assert!(InFlight::try_start("nm-mark-u1").is_none());
        assert!(InFlight::try_start("nm-mark-u2").is_some());
        drop(a);
        assert!(InFlight::try_start("nm-mark-u1").is_some());
    }
}
