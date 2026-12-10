//! Cleanup at the source: move mail older than N days to the other
//! account's trash, but only mail that is known to have reached this server.
//!
//! - Where: the account's "All Mail" when the server marks one with the
//!   `\All` special use (Gmail), else INBOX and the `\Sent` folder.
//! - What goes: a message older than N days whose copy here is accounted for:
//!   - the ledger says it was delivered here (the row of the same size) AND
//!     either the mailbox here still has it (same Message-ID, sender, Date,
//!     about the same size, in any folder: Rave delivered it itself), or the
//!     user deleted it here on purpose (a deletion record, V071: deleted for
//!     good in Rave, or gone from the Trash here); or
//!   - the ledger does not have it, but the mailbox here has a copy with the
//!     same Message-ID, sender, Date and about the same size (`matching`;
//!     mail the user sent must have its copy in Sent). A Message-ID alone is
//!     not enough: anyone can send a message with a copied one.
//!
//!   The ledger alone is not enough either: a copy that silently vanished
//!   here (a bug, a restored backup, a wiped cache) must not cost the one at
//!   the source.
//! - What stays: everything else, listed in the preview with the reason:
//!   "not on this server" (e.g. mail sent from the other account's web mail);
//!   "not delivered" (in the ledger, but refused here or too large, with the
//!   reason); "missing here" (delivered, but neither here any more nor
//!   deleted on purpose; also mail without a Message-ID, which cannot be
//!   looked up here); "deleted elsewhere" (delivered, then deleted outside the
//!   Trash by another mail program: Rave cannot tell that from a mistake);
//!   "imported" (mail "Import the whole account" looked at is never eligible:
//!   its ledger result `import` is not a delivered one, and the copy-here
//!   branch leaves its Message-IDs out; removing an imported archive at the
//!   source would be a separate, confirmed action).
//! - How: UID MOVE to the folder marked `\Trash`; only when the account has
//!   no trash folder are the messages deleted and expunged.
//! - At most `MAX_PER_RUN` messages per run; the rest go next time. A folder
//!   whose UIDVALIDITY changed between the plan and the move is left alone.
//!
//! Gmail: IMAP folders are labels. Deleting a message from INBOX (or any
//! label folder) with `\Deleted` + EXPUNGE only removes that label; the
//! message stays in "[Gmail]/All Mail". Moving it from All Mail to the
//! `\Trash` folder ("[Gmail]/Trash", localised as e.g. "[Gmail]/Papperskorgen")
//! removes every label, and Gmail deletes it for good after 30 days. All
//! Mail holds neither Spam nor Trash, so those are not touched; it does hold
//! sent mail, which is why INBOX + Sent are only used on other servers.

use chrono::Duration as ChronoDuration;
use serde::Serialize;

use super::matching::{local_copies, own_addresses, same_message};
use super::remote::{message_key, RemoteFolder, RemoteSession};
use super::{codes, now, FetchError, FetchService};
use crate::db;
use crate::db::fetch_accounts::FetchAccount;

/// The most messages moved in one run.
pub const MAX_PER_RUN: usize = 2000;
/// Kept messages listed in a preview.
const MAX_LISTED: usize = 50;
const META_CHUNK: usize = 200;

/// A kept message, as listed in the preview.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeptMessage {
    pub folder: String,
    pub date: String,
    pub from: String,
    pub subject: String,
    /// Why it stays: "not_here", "not_delivered" (with `detail`), "different"
    /// (the ledger's message of that ID is another size), "missing_here"
    /// (delivered, but gone here without being deleted on purpose) or
    /// "deleted_elsewhere" (delivered, then deleted by another mail program)
    /// or "imported" (an import brought it or found it here: never cleaned up).
    pub reason: &'static str,
    pub detail: Option<String>,
}

/// What cleanup would do (or did).
#[derive(Debug, Default, Clone, Serialize, PartialEq)]
pub struct Plan {
    /// Where the messages go; `None`: deleted (no trash folder).
    pub trash: Option<String>,
    /// The folders looked at.
    pub folders: Vec<String>,
    /// To move because Rave fetched them and they are still here.
    pub by_ledger: u32,
    /// To move because Rave fetched them and the user deleted them here.
    pub by_deleted: u32,
    /// To move because the mailbox here has them.
    pub by_local: u32,
    /// Older than N days but not known here: left alone.
    pub kept: u32,
    /// Of the kept: in the ledger but never delivered here (refused, too large).
    pub not_delivered: u32,
    /// Of the kept: delivered here, but gone without being deleted on purpose.
    pub missing_here: u32,
    /// Of the kept: brought by "Import the whole account" (never cleaned up).
    pub imported: u32,
    /// Some of the kept ones.
    pub kept_examples: Vec<KeptMessage>,
    /// More than `MAX_PER_RUN` would go; the rest are left for the next run.
    pub capped: bool,
    /// Moved (after a run).
    pub moved: u32,
    /// (folder, its UIDVALIDITY when planned, UIDs to move).
    #[serde(skip)]
    pub selected: Vec<(String, u32, Vec<u32>)>,
}

/// The folders cleanup looks at, and the trash: (sources, trash).
pub fn cleanup_folders(folders: &[RemoteFolder]) -> (Vec<String>, Option<String>) {
    let selectable = || folders.iter().filter(|f| !f.has("\\Noselect"));
    let trash = selectable().find(|f| f.has("\\Trash")).map(|f| f.name.clone());
    if let Some(all) = selectable().find(|f| f.has("\\All")) {
        return (vec![all.name.clone()], trash);
    }
    let mut sources = vec![
        selectable()
            .find(|f| f.name.eq_ignore_ascii_case("INBOX"))
            .map(|f| f.name.clone())
            .unwrap_or_else(|| "INBOX".into()),
    ];
    if let Some(sent) = selectable().find(|f| f.has("\\Sent")) {
        sources.push(sent.name.clone());
    }
    (sources, trash)
}

/// Work out what cleanup would move. The folders end up unselected.
pub async fn plan(
    svc: &FetchService,
    user_hash: &str,
    account: &FetchAccount,
    days: u32,
    session: &mut dyn RemoteSession,
) -> Result<Plan, FetchError> {
    let folders = session.list_folders().await?;
    let (sources, trash) = cleanup_folders(&folders);
    let before = chrono::Utc::now().date_naive() - ChronoDuration::days(days as i64);
    let creds = svc.local_login(user_hash);
    let mut own = own_addresses(svc, user_hash, account).await;
    // All Mail (Gmail) mixes sent and received mail: the addresses the user
    // sends as at the source (aliases too) come from its Sent folder.
    if let Some(sent) = folders.iter().find(|f| f.has("\\Sent") && !f.has("\\Noselect"))
        && sources.iter().any(|s| folders.iter().any(|f| &f.name == s && f.has("\\All")))
    {
        own.extend(super::matching::sent_senders(session, &sent.name).await?);
    }
    let mut p = Plan { trash, folders: sources.clone(), ..Plan::default() };
    let mut searches = 0usize;
    let mut total = 0usize;
    'folders: for folder in &sources {
        if p.trash.as_deref() == Some(folder.as_str()) {
            continue;
        }
        let selected = session.select(folder).await?;
        // Mail in the source's Sent folder was sent: its copy here must be in Sent.
        let in_sent = folders.iter().any(|f| &f.name == folder && f.has("\\Sent"));
        let uids = session.uids_before(before).await?;
        let mut chosen = Vec::new();
        for chunk in uids.chunks(META_CHUNK) {
            let metas = session.fetch_meta(chunk).await?;
            let keys: Vec<String> = metas.iter().map(message_key).collect();
            let id = account.id;
            let ledger = {
                let keys = keys.clone();
                db::pool::with_user_db(&svc.db, user_hash, move |c| db::fetch_accounts::ledger_rows(c, id, &keys))
                    .await
                    .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?
            };
            // Delivered mail the user deleted here on purpose needs no look-up;
            // every other message with a Message-ID is looked for here.
            let delivered: Vec<String> = metas
                .iter()
                .zip(&keys)
                .filter(|(m, k)| m.message_id.is_some() && ledger.get(*k).is_some_and(|(r, _)| db::fetch_accounts::is_delivered(r)))
                .map(|(_, k)| k.clone())
                .collect();
            let tombs = db::pool::with_user_db(&svc.db, user_hash, move |c| db::fetch_accounts::tombstones(c, &delivered))
                .await
                .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?;
            // Mail an import brought (or found here) is never trashed by a copy here.
            let imported = {
                let ids: Vec<String> = metas.iter().zip(&keys).filter(|(m, _)| m.message_id.is_some()).map(|(_, k)| k.clone()).collect();
                db::pool::with_user_db(&svc.db, user_hash, move |c| db::fetch_import::imported_ids(c, &ids))
                    .await
                    .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?
            };
            let no_one = std::collections::HashSet::new();
            // A deletion record of this very message (sender, date, size).
            let deleted = |m: &super::remote::RemoteMeta, k: &String, deliberate: bool| {
                tombs.get(k).is_some_and(|t| {
                    t.iter().any(|(c, d)| *d == deliberate && same_message(m, std::slice::from_ref(c), &no_one, false))
                })
            };
            let ask: Vec<String> = metas
                .iter()
                .zip(&keys)
                .filter(|(m, k)| m.message_id.is_some() && !deleted(m, k, true))
                .filter(|(_, k)| ledger.get(*k).is_none_or(|(r, _)| db::fetch_accounts::is_delivered(r)))
                .filter(|(_, k)| ledger.contains_key(*k) || !imported.contains(*k))
                .map(|(_, k)| k.clone())
                .collect();
            let copies = local_copies(svc, user_hash, creds.as_ref(), &ask, &mut searches).await?;
            for (m, k) in metas.iter().zip(&keys) {
                let keep = match ledger.get(k) {
                    Some((result, _)) if !db::fetch_accounts::is_delivered(result) => {
                        p.not_delivered += 1;
                        Some(("not_delivered", Some(result.clone())))
                    }
                    Some((_, size)) if *size != 0 && *size != m.size => Some(("different", None)),
                    // Rave delivered it itself: its copy may be in any folder
                    // here, also when it is from the user's own address.
                    Some(_) if copies.get(k).is_some_and(|c| same_message(m, c, &no_one, false)) => {
                        p.by_ledger += 1;
                        None
                    }
                    Some(_) if deleted(m, k, true) => {
                        p.by_deleted += 1;
                        None
                    }
                    Some(_) if deleted(m, k, false) => {
                        p.missing_here += 1;
                        Some(("deleted_elsewhere", None))
                    }
                    Some(_) => {
                        p.missing_here += 1;
                        Some(("missing_here", None))
                    }
                    None if imported.contains(k) => {
                        p.imported += 1;
                        Some(("imported", None))
                    }
                    None if copies.get(k).is_some_and(|c| same_message(m, c, &own, in_sent)) => {
                        p.by_local += 1;
                        None
                    }
                    None => Some(("not_here", None)),
                };
                match keep {
                    Some((reason, detail)) => {
                        p.kept += 1;
                        if p.kept_examples.len() < MAX_LISTED {
                            p.kept_examples.push(KeptMessage {
                                folder: folder.clone(),
                                date: m.date.clone(),
                                from: m.from.clone(),
                                subject: m.subject.clone(),
                                reason,
                                detail,
                            });
                        }
                    }
                    None => {
                        chosen.push(m.uid);
                        total += 1;
                        if total >= MAX_PER_RUN {
                            p.capped = true;
                            p.selected.push((folder.clone(), selected.uid_validity, chosen));
                            break 'folders;
                        }
                    }
                }
            }
        }
        p.selected.push((folder.clone(), selected.uid_validity, chosen));
    }
    Ok(p)
}

/// Plan and carry out a cleanup, recording the result.
pub async fn run(
    svc: &FetchService,
    user_hash: &str,
    account: &FetchAccount,
    days: u32,
    session: &mut dyn RemoteSession,
) -> Result<Plan, FetchError> {
    let mut p = plan(svc, user_hash, account, days, session).await?;
    for (folder, uid_validity, uids) in &p.selected {
        if uids.is_empty() {
            continue;
        }
        // The UIDs are only valid while UIDVALIDITY is unchanged.
        if session.select(folder).await?.uid_validity != *uid_validity {
            tracing::warn!(account = account.id, folder = %folder, "Other accounts: folder renumbered during cleanup, left for the next run");
            continue;
        }
        for chunk in uids.chunks(500) {
            match &p.trash {
                Some(trash) => session.move_to(chunk, trash).await?,
                None => session.delete(chunk).await?,
            }
            p.moved += chunk.len() as u32;
        }
    }
    tracing::info!(
        account = account.id,
        moved = p.moved,
        still_here = p.by_ledger + p.by_local,
        deleted_here = p.by_deleted,
        kept = p.kept,
        missing_here = p.missing_here,
        capped = p.capped,
        to_trash = p.trash.is_some(),
        "Other accounts: cleaned up at the source"
    );
    let (id, at, moved) = (account.id, now(), p.moved);
    let _ = db::pool::with_user_db(&svc.db, user_hash, move |c| db::fetch_accounts::set_cleanup_result(c, id, at, moved)).await;
    Ok(p)
}

impl FetchService {
    /// Preview (`execute` false) or run a cleanup of one account now.
    #[allow(unreachable_code, unused_variables)]
    pub async fn cleanup_now(&self, user_hash: &str, id: i64, days: u32, execute: bool) -> Result<Plan, FetchError> {
        // Read-only contract: cleanup at the source is never executed.
        if super::is_read_only() {
            return Ok(Plan::default());
        }

        let lock = self.account_lock(user_hash, id);
        let _one = lock.lock().await;
        let account = self.load_fetchable(user_hash, id).await?;
        let login = self.login_for(user_hash, &account).await?;
        let mut session = self.connector.connect(&login).await?;
        let result = if execute {
            run(self, user_hash, &account, days, session.as_mut()).await
        } else {
            plan(self, user_hash, &account, days, session.as_mut()).await
        };
        session.logout().await;
        result
    }
}
