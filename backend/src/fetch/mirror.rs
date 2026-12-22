//! Delete at the source too: mirror deletions here to the other account on
//! the next run, whatever the message's age (the account's setting
//! `mirror_deletes`, off by default).
//!
//! - What counts: a fetched message deleted for good here (Delete forever,
//!   the Trash emptied, a deleted folder, or gone from the Trash: the
//!   deliberate deletion records of V071) since mirroring was turned on, with
//!   no copy left here; with the Trash level also one whose every copy here
//!   is in the Trash. Moved back out of the Trash before the next run, it is
//!   no longer a candidate and nothing happens. Mail already in the Trash
//!   here when mirroring (or its Trash level) was turned on is never a
//!   candidate (`settle_trashed_before`): it was put there before the user
//!   chose to have that reach the source.
//! - Only mail of the account's current server and login: changing either
//!   settles the old ledger rows (`settle_stale`).
//! - Only mail this account's ongoing fetch delivered here (its ledger rows
//!   with a delivered result); never mail an import brought (its rows are
//!   left out), never mail without a Message-ID (it cannot be found again).
//! - Found at the source by Message-ID: in All Mail when the account has one
//!   (Gmail: moving it from there removes every label), else in the folder
//!   it was fetched from (or last moved to by a spam report). The message
//!   found must be the same as the one here (sender, Date and about the same
//!   size as the deletion record or the copy in the Trash, and the size the
//!   ledger noted); another one with that ID stays ("different"). One
//!   message is moved, never more: the one fetched (same folder, UID and
//!   UIDVALIDITY as the ledger row) when it is there, else the only match;
//!   with several matches and none of them that one, all stay ("ambiguous").
//! - How: moved to the source's `\Trash` folder, else the folder the user
//!   picked as its trash (`cleanup::trash_for`, checked to still be there at
//!   each run; UID MOVE, or COPY + UID EXPUNGE with UIDPLUS; see
//!   `RemoteSession::move_to`), never expunged outright. An account without
//!   a trash folder (none marked, none picked, or the picked one gone), or a
//!   server with neither MOVE nor UIDPLUS, gets nothing mirrored: the reason
//!   is noted on the account (`mirror_blocked`, shown in Settings) and the
//!   deletions wait.
//! - When: after each fetch run of the account (the 5-minute poll, IDLE news,
//!   *Fetch now*), at most `MAX_PER_RUN` messages, the rest next time. A
//!   failure waits 5 minutes, doubling to 6 hours; the fetch itself goes on.
//! - Once done (moved, already gone at the source, or different) a ledger
//!   row is not looked at again. Restoring the copy here afterwards does not
//!   restore it at the source: it is in the source's trash (Gmail empties
//!   that after 30 days), where it can be restored by hand.

use std::collections::HashSet;

use serde::Serialize;

use super::cleanup::trash_for;
use super::matching::{local_copies, same_message};
use super::remote::{can_move, RemoteSession};
use super::{codes, now, FetchError, FetchService};
use crate::db;
use crate::db::fetch_accounts::mirror::blocked;
use crate::db::activity_log::MessageRow;
use crate::db::fetch_accounts::{mirror, FetchAccount, MirrorCandidate, MirrorReason};

/// The most messages looked at per run.
pub const MAX_PER_RUN: usize = 200;
/// Messages listed in a preview.
const MAX_LISTED: usize = 50;
/// Waits after a failed run: doubling from the first to the last.
const RETRY_FIRST: i64 = 5 * 60;
const RETRY_MAX: i64 = 6 * 3600;

/// Mirror results kept on the ledger row.
pub mod result {
    pub const MOVED: &str = "moved";
    pub const GONE: &str = "gone";
    pub const DIFFERENT: &str = "different";
    /// More than one message at the source matched: none was moved.
    pub const AMBIGUOUS: &str = "ambiguous";
}

use crate::activity_log::status as log_status;

/// The UIDs at the source of one message to go, and its ledger row.
type Chosen = (Vec<u32>, i64);

/// A message to go, as listed in the preview.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MirrorItem {
    pub folder: String,
    pub date: String,
    pub from: String,
    pub subject: String,
    /// "deleted" (deleted for good here) or "trash" (in the Trash here).
    pub reason: &'static str,
}

/// What mirroring would do (or did).
#[derive(Debug, Default, Clone, Serialize, PartialEq)]
pub struct MirrorPlan {
    /// The account's level: "off", "deleted" or "trash".
    pub level: String,
    /// Where the messages go (the source's `\Trash` folder, or the one picked).
    pub trash: Option<String>,
    /// Why nothing goes (`mirror::blocked`: no trash folder, the picked one
    /// gone, no safe move);
    /// the deletions wait until it is cleared.
    pub blocked: Option<&'static str>,
    /// To go because they were deleted for good here.
    pub deleted: u32,
    /// To go because they are in the Trash here.
    pub trashed: u32,
    /// Already gone at the source: nothing to do.
    pub gone: u32,
    /// Another message with that Message-ID at the source: left there.
    pub different: u32,
    /// Several messages at the source match the one deleted here (a copied
    /// Message-ID with the same sender, Date and size): all left there.
    pub ambiguous: u32,
    /// A copy is still here after all (in a folder Rave has not fully
    /// loaded): left for now.
    pub still_here: u32,
    /// Some of those to go.
    pub items: Vec<MirrorItem>,
    /// More than `MAX_PER_RUN` were looked for; the rest wait for the next run.
    pub capped: bool,
    /// Moved (after a run).
    pub moved: u32,
    /// (folder, its UIDVALIDITY when planned, (UIDs, ledger id) to move).
    #[serde(skip)]
    selected: Vec<(String, u32, Vec<Chosen>)>,
    /// Ledger rows settled without a move: (id, result).
    #[serde(skip)]
    settled: Vec<(i64, &'static str)>,
    /// Sizes of the messages to move, by ledger id.
    #[serde(skip)]
    sizes: std::collections::HashMap<i64, u64>,
    /// The messages to move as the Activity log lists them, by ledger id.
    #[serde(skip)]
    listed: std::collections::HashMap<i64, MessageRow>,
    /// The ledger rows settled without a move, as the Activity log lists them.
    #[serde(skip)]
    settled_listed: Vec<MessageRow>,
}

/// The Activity log's entry of a run: what started it, and the entry once
/// written (a run with something to do).
#[derive(Debug)]
pub struct LogCtx {
    pub trigger: &'static str,
    pub entry: Option<i64>,
    /// Moves confirmed so far.
    pub moved: u32,
    /// Ends the entry as interrupted if the run is dropped before it is finished.
    watch: Option<crate::activity_log::Watch>,
}

impl LogCtx {
    pub fn new(trigger: &'static str) -> Self {
        LogCtx { trigger, entry: None, moved: 0, watch: None }
    }

    fn finished(&mut self) {
        if let Some(w) = self.watch.as_mut() {
            w.done();
        }
    }
}

async fn user_db<T: Send + 'static>(
    svc: &FetchService,
    user_hash: &str,
    f: impl FnOnce(&rusqlite::Connection) -> Result<T, String> + Send + 'static,
) -> Result<T, FetchError> {
    db::pool::with_user_db(&svc.db, user_hash, f).await.map_err(|e| FetchError::new(codes::PROTOCOL, &e))
}

/// Work out which deletions here go at the source. Touches the source only
/// when there is something to look for; the folders end up unselected.
pub async fn plan(svc: &FetchService, user_hash: &str, account: &FetchAccount, session: &mut dyn RemoteSession) -> Result<MirrorPlan, FetchError> {
    let mut p = MirrorPlan { level: account.mirror_deletes.clone(), ..MirrorPlan::default() };
    if !mirror::valid(&account.mirror_deletes) || account.mirror_deletes == mirror::OFF {
        p.level = mirror::OFF.into();
        return Ok(p);
    }
    let (id, trash_level) = (account.id, account.mirror_deletes == mirror::TRASH);
    // Turned on without a time (never by the settings): from now on.
    let since = account.mirror_since.unwrap_or_else(now);
    let mut candidates = user_db(svc, user_hash, move |c| db::fetch_accounts::mirror_candidates(c, id, since, trash_level, MAX_PER_RUN)).await?;
    if candidates.is_empty() {
        return Ok(p);
    }
    p.capped = candidates.len() >= MAX_PER_RUN;

    // Deleted for good, but is a copy left in a folder the cache does not
    // fully hold? Then it is not deleted here.
    let creds = svc.local_login(user_hash);
    let deleted_keys: Vec<String> = candidates.iter().filter(|c| c.reason == MirrorReason::Deleted).map(|c| c.message_key.clone()).collect();
    let mut searches = 0usize;
    let copies = local_copies(svc, user_hash, creds.as_ref(), &deleted_keys, &mut searches).await?;
    candidates.retain(|c| {
        let here = c.reason == MirrorReason::Deleted && copies.contains_key(&c.message_key);
        if here {
            p.still_here += 1;
        }
        !here
    });
    if candidates.is_empty() {
        return Ok(p);
    }

    let folders = session.list_folders().await?;
    // Only ever to a trash folder, and only by a move that touches no other
    // message: else nothing is looked at, and nothing is settled.
    let trash = match trash_for(&folders, account.trash_folder.as_deref()) {
        Ok(t) => t,
        Err(why) => {
            p.blocked = Some(why);
            return Ok(p);
        }
    };
    if !can_move(session).await? {
        p.blocked = Some(blocked::NO_MOVE);
        return Ok(p);
    }
    p.trash = Some(trash);
    let listed = |name: &str| folders.iter().any(|f| f.name == name && !f.has("\\Noselect"));
    let all = folders.iter().find(|f| f.has("\\All") && !f.has("\\Noselect")).map(|f| f.name.clone());
    // All Mail first (every label goes), then where each was fetched from.
    let mut order: Vec<String> = all.iter().cloned().collect();
    for c in &candidates {
        if !order.contains(&c.remote_folder) {
            order.push(c.remote_folder.clone());
        }
    }
    let no_one = HashSet::new();
    let mut found: HashSet<i64> = HashSet::new();
    // Looked at in All Mail (it had that Message-ID): decided there, not
    // looked for again where it was fetched from (a subset of All Mail).
    let mut decided: HashSet<i64> = HashSet::new();
    let mut different: HashSet<i64> = HashSet::new();
    let mut ambiguous: HashSet<i64> = HashSet::new();
    for folder in &order {
        // Never from the trash itself; a folder gone at the source has nothing.
        if p.trash.as_deref() == Some(folder.as_str()) || !listed(folder) {
            continue;
        }
        let in_all = Some(folder) == all.as_ref();
        let here: Vec<&MirrorCandidate> = candidates
            .iter()
            .filter(|c| !found.contains(&c.ledger_id) && !decided.contains(&c.ledger_id) && (in_all || &c.remote_folder == folder))
            .collect();
        if here.is_empty() {
            continue;
        }
        let selected = session.select(folder).await?;
        let mut chosen = Vec::new();
        for c in here {
            let uids = session.search_message_id(&c.message_key).await?;
            if uids.is_empty() {
                continue;
            }
            if in_all {
                decided.insert(c.ledger_id);
            }
            let metas = session.fetch_meta(&uids).await?;
            let same: Vec<_> = metas
                .iter()
                .filter(|m| m.message_id.as_deref() == Some(c.message_key.as_str()))
                .filter(|m| (c.size == 0 || c.size == m.size) && same_message(m, &c.proof, &no_one, false))
                .collect();
            if same.is_empty() {
                different.insert(c.ledger_id);
                continue;
            }
            // The very message fetched, when this is its folder and it was not
            // renumbered; else exactly one may match: a second message with a
            // copied Message-ID (and the same sender, Date and size) makes it
            // unclear which one was deleted here, and both stay.
            let exact = (&c.remote_folder == folder && c.uid_validity == selected.uid_validity)
                .then(|| same.iter().find(|m| m.uid == c.remote_uid))
                .flatten();
            let m = match (exact, same.as_slice()) {
                (Some(m), _) => *m,
                (None, [m]) => *m,
                (None, _) => {
                    ambiguous.insert(c.ledger_id);
                    different.remove(&c.ledger_id);
                    continue;
                }
            };
            found.insert(c.ledger_id);
            different.remove(&c.ledger_id);
            match c.reason {
                MirrorReason::Deleted => p.deleted += 1,
                MirrorReason::Trash => p.trashed += 1,
            }
            if p.items.len() < MAX_LISTED {
                p.items.push(MirrorItem {
                    folder: folder.clone(),
                    date: m.date.clone(),
                    from: m.from.clone(),
                    subject: m.subject.clone(),
                    reason: if c.reason == MirrorReason::Deleted { "deleted" } else { "trash" },
                });
            }
            p.sizes.insert(c.ledger_id, u64::from(m.size));
            p.listed.insert(
                c.ledger_id,
                crate::activity_log::message(log_status::MOVED, Some(folder.as_str()), p.trash.as_deref(), &m.subject, &m.from, &m.date, Some(&c.message_key)),
            );
            chosen.push((vec![m.uid], c.ledger_id));
        }
        if !chosen.is_empty() {
            p.selected.push((folder.clone(), selected.uid_validity, chosen));
        }
    }
    for c in &candidates {
        if found.contains(&c.ledger_id) {
            continue;
        }
        let status = if ambiguous.contains(&c.ledger_id) {
            p.ambiguous += 1;
            p.settled.push((c.ledger_id, result::AMBIGUOUS));
            log_status::AMBIGUOUS
        } else if different.contains(&c.ledger_id) {
            p.different += 1;
            p.settled.push((c.ledger_id, result::DIFFERENT));
            log_status::DIFFERENT
        } else {
            p.gone += 1;
            p.settled.push((c.ledger_id, result::GONE));
            log_status::GONE
        };
        // What is known of it here: the sender and Date of the copy deleted.
        let (from, date) = c.proof.first().map(|p| (p.from.clone(), p.date_epoch)).unwrap_or_default();
        let date = chrono::DateTime::from_timestamp(date, 0).filter(|_| date > 0).map(|d| d.to_rfc2822()).unwrap_or_default();
        p.settled_listed.push(crate::activity_log::message(status, Some(c.remote_folder.as_str()), None, "", &from, &date, Some(&c.message_key)));
    }
    Ok(p)
}

/// The policy in effect, as the Activity log keeps it.
fn policy(account: &FetchAccount, trash: Option<&str>) -> serde_json::Value {
    serde_json::json!({ "level": account.mirror_deletes, "trash": trash, "since": account.mirror_since })
}

fn counts(p: &MirrorPlan) -> serde_json::Value {
    serde_json::json!({
        "moved": p.moved, "deleted": p.deleted, "trashed": p.trashed, "gone": p.gone,
        "different": p.different, "ambiguous": p.ambiguous, "still_here": p.still_here, "capped": p.capped,
    })
}

/// Plan and carry out the mirrored deletions, noting each on its ledger row
/// and in the Activity log (`log`; a failure is the caller's to log, see
/// `log_failure`).
pub async fn run(
    svc: &FetchService,
    user_hash: &str,
    account: &FetchAccount,
    session: &mut dyn RemoteSession,
    log: &mut LogCtx,
) -> Result<MirrorPlan, FetchError> {
    use crate::activity_log::{self as alog, kind, outcome};
    let mut p = plan(svc, user_hash, account, session).await?;
    // Noted only when there was something to mirror (the source was looked at).
    let looked = p.blocked.is_some() || p.trash.is_some();
    if looked && account.mirror_blocked.as_deref() != p.blocked {
        let (id, why) = (account.id, p.blocked);
        user_db(svc, user_hash, move |c| db::fetch_accounts::set_mirror_blocked(c, id, why)).await?;
        // Logged when it changes, not at every run while it lasts.
        if let Some(why) = why {
            let mut entry = alog::account_entry(account, kind::MIRROR, log.trigger, outcome::BLOCKED);
            entry.error_code = Some(alog::blocked_code(why));
            entry.details = serde_json::json!({ "counts": counts(&p), "policy": policy(account, None), "blocked": why });
            alog::record(&svc.db, user_hash, entry).await;
        }
    }
    if let Some(why) = p.blocked {
        tracing::warn!(account = account.id, reason = why, "Other accounts: deletions not mirrored to the source");
        return Ok(p);
    }
    let Some(trash) = p.trash.clone() else { return Ok(p) };
    {
        let mut entry = alog::account_entry(account, kind::MIRROR, log.trigger, outcome::RUNNING);
        entry.details = serde_json::json!({ "counts": counts(&p), "policy": policy(account, Some(&trash)) });
        log.entry = alog::record(&svc.db, user_hash, entry).await;
        log.watch = Some(alog::Watch::new(&svc.db, user_hash, log.entry));
    }
    for (folder, uid_validity, chosen) in &p.selected {
        // The UIDs are only valid while UIDVALIDITY is unchanged.
        if session.select(folder).await?.uid_validity != *uid_validity {
            tracing::warn!(account = account.id, folder = %folder, "Other accounts: folder renumbered while mirroring deletions, left for the next run");
            continue;
        }
        for chunk in chosen.chunks(100) {
            let uids: Vec<u32> = chunk.iter().flat_map(|(u, _)| u.iter().copied()).collect();
            let rows = |status: &str| -> Vec<MessageRow> {
                chunk.iter().filter_map(|(_, id)| p.listed.get(id)).map(|m| MessageRow { status: status.to_string(), ..m.clone() }).collect()
            };
            if let Err(e) = session.move_to(&uids, &trash).await {
                // Refused: not moved. The connection dropped: sent, but not
                // confirmed, so it may or may not have moved.
                alog::add_messages(&svc.db, user_hash, log.entry, rows(alog::move_failed(&e))).await;
                return Err(e);
            }
            alog::add_messages(&svc.db, user_hash, log.entry, rows(log_status::MOVED)).await;
            log.moved += chunk.len() as u32;
            p.moved += chunk.len() as u32;
            let bytes = chunk.iter().filter_map(|(_, id)| p.sizes.get(id)).sum();
            svc.db.stats().messages(user_hash, crate::internal_stats::Key::SourceRemoved, crate::internal_stats::Key::SourceRemovedBytes, chunk.len() as u64, bytes);
            let (ids, at): (Vec<i64>, i64) = (chunk.iter().map(|(_, id)| *id).collect(), now());
            user_db(svc, user_hash, move |c| ids.iter().try_for_each(|id| db::fetch_accounts::set_mirrored(c, *id, result::MOVED, at))).await?;
        }
    }
    let (settled, at) = (p.settled.clone(), now());
    if !settled.is_empty() {
        user_db(svc, user_hash, move |c| settled.iter().try_for_each(|(id, r)| db::fetch_accounts::set_mirrored(c, *id, r, at))).await?;
    }
    alog::add_messages(&svc.db, user_hash, log.entry, std::mem::take(&mut p.settled_listed)).await;
    let details = serde_json::json!({ "counts": counts(&p), "policy": policy(account, Some(&trash)) });
    alog::finish(&svc.db, user_hash, log.entry, alog::finish_from(Ok(()), log.moved > 0, details)).await;
    log.finished();
    if p.moved > 0 || p.gone > 0 || p.different > 0 || p.ambiguous > 0 {
        tracing::info!(
            account = account.id,
            moved = p.moved,
            gone = p.gone,
            different = p.different,
            ambiguous = p.ambiguous,
            to_trash = p.trash.is_some(),
            "Other accounts: deletions mirrored to the source"
        );
    }
    Ok(p)
}

/// The Activity log after a failed run: the entry it started (interrupted
/// when moves were confirmed before), else a failure of its own; with the
/// time it is tried again when known.
pub async fn log_failure(svc: &FetchService, user_hash: &str, account: &FetchAccount, log: &mut LogCtx, e: &FetchError, retry_at: Option<i64>) {
    use crate::activity_log::{self as alog, kind};
    if log.entry.is_some() {
        let mut f = alog::finish_from(Err(e), log.moved > 0, serde_json::json!({ "counts": { "moved": log.moved } }));
        f.retry_at = retry_at;
        alog::finish(&svc.db, user_hash, log.entry, f).await;
        log.finished();
    } else {
        let mut entry = alog::failed(alog::account_entry(account, kind::MIRROR, log.trigger, ""), e);
        entry.retry_at = retry_at;
        entry.details = serde_json::json!({ "policy": policy(account, None) });
        alog::record_failure(&svc.db, user_hash, entry).await;
    }
}

impl FetchService {
    /// After a fetch run on `session` (started by `trigger`): mirror the
    /// account's deletions when it has that on and no failure is being
    /// waited out. Never fails the fetch; returns how many were moved. The
    /// session's selected folder changes.
    pub async fn mirror_after_fetch(&self, user_hash: &str, account: &FetchAccount, session: &mut dyn RemoteSession, trigger: &str) -> u32 {
        // Read-only contract: deletions are never mirrored to the source.
        if super::is_read_only() {
            return 0;
        }
        if account.mirror_deletes == mirror::OFF {
            return 0;
        }
        let key = (user_hash.to_string(), account.id);
        let at = now();
        let waited = match self.workers.mirror_retry.lock().unwrap().get(&key) {
            Some((until, _)) if *until > at => return 0,
            Some(_) => true,
            None => false,
        };
        let trigger = match trigger {
            _ if waited => crate::activity_log::trigger::RETRY,
            crate::activity_log::trigger::MANUAL => crate::activity_log::trigger::MANUAL,
            crate::activity_log::trigger::SETTINGS => crate::activity_log::trigger::SETTINGS,
            _ => crate::activity_log::trigger::AUTO,
        };
        let mut log = LogCtx::new(trigger);
        match run(self, user_hash, account, session, &mut log).await {
            Ok(p) => {
                self.workers.mirror_retry.lock().unwrap().remove(&key);
                p.moved
            }
            Err(e) => {
                let wait = {
                    let mut retry = self.workers.mirror_retry.lock().unwrap();
                    let wait = retry.get(&key).map(|(_, w)| (w * 2).min(RETRY_MAX)).unwrap_or(RETRY_FIRST);
                    retry.insert(key, (at + wait, wait));
                    wait
                };
                tracing::warn!(account = account.id, error = %e, retry_in = wait, "Other accounts: mirroring deletions failed");
                log_failure(self, user_hash, account, &mut log, &e, Some(at + wait)).await;
                0
            }
        }
    }

    /// Forget a failure being waited out (tests).
    #[cfg(test)]
    pub fn mirror_retry_now(&self, user_hash: &str, id: i64) {
        self.workers.mirror_retry.lock().unwrap().remove(&(user_hash.to_string(), id));
    }
}
