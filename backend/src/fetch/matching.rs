//! Is a message at the source the same as one in the mailbox here?
//!
//! A Message-ID alone proves nothing: anyone who has received a message can
//! send another one with the same ID. Cleanup at the source (and skipping
//! existing mail on backfill) therefore also needs the local copy to have the
//! same sender address and the same Date, and a size within a tolerance (the
//! copy here can differ by an added header, or by the DKIM signature Gmail
//! adds to its Sent copy).
//!
//! The copy here is listed at its arrival time when its Date lies more than a
//! day after it (`crate::db::messages::effective_date_epoch`): then its date
//! here is an arrival time no earlier than the arrival at the source (APPEND
//! keeps that, LMTP delivers later) and before the claimed Date.
//!
//! Mail the user sent (From one of their own addresses) must be matched by a
//! copy in the Sent folder here: that is where Rave saves what it sends, while
//! a forged copy sent to the user lands in the Inbox (or Junk) and must not get
//! the user's real sent mail at the source thrown away.

use std::collections::{HashMap, HashSet};

use super::remote::RemoteMeta;
use super::{codes, FetchError, FetchService};
use crate::db;
use crate::db::fetch_accounts::LocalCopy;
use crate::imap::client::ImapCredentials;

/// Server-side Message-ID searches per run when Rave's cache is incomplete.
pub const MAX_LOCAL_SEARCHES: usize = 300;

/// Sizes this close count as the same message.
pub fn sizes_match(a: u32, b: u32) -> bool {
    let (lo, hi) = (a.min(b), a.max(b));
    hi - lo <= 4096.max(hi / 10)
}

/// The address in a From header (`Name <a@b>` → `a@b`), lower case.
pub fn sender_address(from: &str) -> String {
    let inner = match (from.rfind('<'), from.rfind('>')) {
        (Some(a), Some(b)) if a < b => &from[a + 1..b],
        _ => from,
    };
    inner.trim().trim_matches('"').to_lowercase()
}

/// Whether one of `copies` is this remote message. `own` holds the user's
/// own addresses (lower case): mail from them must be in Sent here, and so
/// must any message with `in_sent` (it is in the source's Sent folder, so it
/// was sent, whatever From it shows: a send-as alias Rave does not know).
pub fn same_message(meta: &RemoteMeta, copies: &[LocalCopy], own: &HashSet<String>, in_sent: bool) -> bool {
    let from = sender_address(&meta.from);
    let date = crate::db::messages::parse_date_epoch(&meta.date);
    if from.is_empty() || date == 0 {
        return false;
    }
    let sent_by_user = in_sent || own.contains(&from);
    let arrival = meta.internal_date.map(|d| d.timestamp());
    copies.iter().any(|c| {
        c.from == from && same_date(c.date_epoch, date, arrival) && sizes_match(c.size, meta.size) && (!sent_by_user || c.sent)
    })
}

/// Whether a copy listed here at `here` has the Date `header` (both Unix
/// seconds) of a message that arrived at the source at `arrival`: the same
/// Date, or, for a Date more than a day after that arrival, a later arrival
/// here that replaced it (see the module comment).
fn same_date(here: i64, header: i64, arrival: Option<i64>) -> bool {
    here == header
        || arrival.is_some_and(|a| {
            header > a + crate::db::messages::DATE_TOLERANCE_SECS
                && here >= a
                && here < header - crate::db::messages::DATE_TOLERANCE_SECS
        })
}

/// Senders of the most recent mail in the source's Sent folder: the
/// addresses (aliases included) the user sends as from that account.
pub async fn sent_senders(session: &mut dyn super::remote::RemoteSession, sent_folder: &str) -> Result<HashSet<String>, FetchError> {
    session.examine(sent_folder).await?;
    // From the top down: only the latest are searched for.
    let recent = session.uids_latest(SENT_SAMPLE).await?;
    let mut out = HashSet::new();
    for chunk in recent.chunks(200) {
        for m in session.fetch_meta(chunk).await? {
            let a = sender_address(&m.from);
            if a.contains('@') {
                out.insert(a);
            }
        }
    }
    Ok(out)
}

/// How many of the latest sent messages `sent_senders` looks at.
const SENT_SAMPLE: usize = 2000;

/// The user's own addresses: their login here, the account's login, and
/// every identity.
pub async fn own_addresses(svc: &FetchService, user_hash: &str, account: &db::fetch_accounts::FetchAccount) -> HashSet<String> {
    let mut own: HashSet<String> = [account.username.to_lowercase(), account.local_login.to_lowercase()].into_iter().collect();
    if let Ok(ids) = db::pool::with_user_db(&svc.db, user_hash, db::identities::list_identities).await {
        own.extend(ids.into_iter().map(|i| i.email.to_lowercase()));
    }
    own.retain(|a| a.contains('@'));
    own
}

/// The copies of these Message-IDs in the mailbox here: Rave's cache first
/// (it holds the headers of every folder once loaded), then, for folders
/// whose cache is still incomplete, a `SEARCH HEADER Message-ID` on the
/// server and the found messages' headers (at most `MAX_LOCAL_SEARCHES`
/// searches per run; needs the user's login).
pub async fn local_copies(
    svc: &FetchService,
    user_hash: &str,
    creds: Option<&ImapCredentials>,
    message_ids: &[String],
    searches: &mut usize,
) -> Result<HashMap<String, Vec<LocalCopy>>, FetchError> {
    if message_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (mut found, incomplete) = {
        let ids = message_ids.to_vec();
        db::pool::with_user_db(&svc.db, user_hash, move |c| {
            let folders: HashMap<String, String> = db::folders::get_all_folders(c)?.into_iter().map(|f| (f.name, f.flags)).collect();
            let incomplete = db::fetch_accounts::incompletely_cached_folders(c)?
                .into_iter()
                .map(|f| {
                    let sent = db::fetch_accounts::is_sent_folder(&f, folders.get(&f).map(String::as_str).unwrap_or(""));
                    (f, sent)
                })
                .collect::<Vec<_>>();
            Ok((db::fetch_accounts::local_copies(c, &ids)?, incomplete))
        })
        .await
        .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?
    };
    let Some(creds) = creds else { return Ok(found) };
    for id in message_ids.iter().filter(|id| !found.contains_key(*id)).cloned().collect::<Vec<_>>() {
        for (folder, sent) in &incomplete {
            if *searches >= MAX_LOCAL_SEARCHES {
                return Ok(found);
            }
            *searches += 1;
            let uids = svc.local_imap.find_uids_by_message_id(creds, folder, &id).await.unwrap_or_default();
            if uids.is_empty() {
                continue;
            }
            let set = super::remote::uid_set(&uids);
            let headers = svc.local_imap.fetch_headers_basic(creds, folder, &set).await.unwrap_or_default();
            let copies: Vec<LocalCopy> = headers
                .into_iter()
                .filter(|h| h.message_id.as_deref() == Some(id.as_str()))
                .map(|h| LocalCopy {
                    folder: folder.clone(),
                    from: h.from.first().map(|a| a.address.to_lowercase()).unwrap_or_default(),
                    date_epoch: h.date_epoch,
                    size: h.size,
                    sent: *sent,
                })
                .collect();
            if !copies.is_empty() {
                found.insert(id.clone(), copies);
                break;
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(from: &str, date: &str, size: u32) -> RemoteMeta {
        RemoteMeta {
            uid: 1,
            size,
            internal_date: None,
            flags: vec![],
            message_id: Some("<m@x>".into()),
            date: date.into(),
            from: from.into(),
            subject: String::new(),
        }
    }

    const DATE: &str = "Fri, 4 Dec 2026 10:00:00 +0100";

    fn copy(from: &str, size: u32, sent: bool) -> LocalCopy {
        LocalCopy {
            folder: if sent { "Sent".into() } else { "INBOX".into() },
            from: from.into(),
            date_epoch: crate::db::messages::parse_date_epoch(DATE),
            size,
            sent,
        }
    }

    #[test]
    fn needs_sender_date_and_size() {
        let own = HashSet::new();
        let m = meta("Carol <Carol@Example.com>", DATE, 10_000);
        assert!(same_message(&m, &[copy("carol@example.com", 10_150, false)], &own, false), "an added header is fine");
        assert!(!same_message(&m, &[copy("mallory@example.com", 10_000, false)], &own, false));
        assert!(!same_message(&m, &[copy("carol@example.com", 40_000, false)], &own, false));
        assert!(!same_message(&meta("carol@example.com", "Sat, 5 Dec 2026 10:00:00 +0100", 10_000), &[copy("carol@example.com", 10_000, false)], &own, false));
        assert!(!same_message(&meta("carol@example.com", "not a date", 10_000), &[copy("carol@example.com", 10_000, false)], &own, false));
    }

    /// The forged copy of the user's own sent mail arrives in the Inbox: it
    /// must not count, only the copy in Sent does.
    #[test]
    fn mail_from_the_user_must_be_in_sent() {
        let own: HashSet<String> = ["anna@gmail.com".to_string()].into();
        let m = meta("Anna <anna@gmail.com>", DATE, 5000);
        assert!(!same_message(&m, &[copy("anna@gmail.com", 5000, false)], &own, false));
        assert!(same_message(&m, &[copy("anna@gmail.com", 5800, true)], &own, false), "Gmail's Sent copy has a DKIM signature more");
    }

    /// In the source's Sent folder the message was sent, whatever its From
    /// says (an alias Rave does not know): only a copy in Sent counts.
    #[test]
    fn mail_in_the_source_sent_folder_must_be_in_sent() {
        let own = HashSet::new();
        let m = meta("Anna <alias@unknown.example>", DATE, 5000);
        assert!(!same_message(&m, &[copy("alias@unknown.example", 5000, false)], &own, true));
        assert!(same_message(&m, &[copy("alias@unknown.example", 5000, true)], &own, true));
    }

    /// A Date far after the arrival is listed here at the arrival time (APPEND
    /// keeps it, LMTP delivers a little later): still the same message.
    #[test]
    fn a_future_date_matches_the_arrival_time_here() {
        let own = HashSet::new();
        let future = "Fri, 25 Dec 2026 10:00:00 +0000";
        let arrived = chrono::DateTime::parse_from_rfc3339("2026-12-09T10:00:00+00:00").unwrap();
        let m = RemoteMeta { internal_date: Some(arrived), ..meta("carol@example.com", future, 5000) };
        let here = |at: i64| LocalCopy { date_epoch: at, ..copy("carol@example.com", 5000, false) };
        let a = arrived.timestamp();
        assert!(same_message(&m, &[here(a)], &own, false), "appended with the arrival time");
        assert!(same_message(&m, &[here(a + 600)], &own, false), "delivered over LMTP later");
        assert!(same_message(&m, &[here(crate::db::messages::parse_date_epoch(future))], &own, false), "cached before the rule");
        assert!(!same_message(&m, &[here(a - 600)], &own, false), "before it arrived at the source");
        // A believable Date still has to match exactly.
        let near = RemoteMeta { internal_date: Some(arrived), ..meta("carol@example.com", "Wed, 9 Dec 2026 12:00:00 +0000", 5000) };
        assert!(!same_message(&near, &[here(a)], &own, false));
    }

    #[test]
    fn sender_addresses() {
        assert_eq!(sender_address("\"Doe, J\" <J@X.org>"), "j@x.org");
        assert_eq!(sender_address(" j@x.org "), "j@x.org");
    }
}
