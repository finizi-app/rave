//! Spam report-back: teach the other account's spam filter what the user
//! decides here.
//!
//! - A fetched message moved into Junk here is moved into the spam folder at
//!   the source; one moved out of Junk (not to Trash) goes back to the
//!   source's INBOX. Both directions, so the provider learns either way.
//! - The moves are found in Rave's cache of the mailbox, which the sync keeps
//!   up to date whichever mail program moved the message (Rave, Thunderbird,
//!   a phone), checked every minute. The first time a fetched message is seen
//!   here only its place is noted: mail the server's own filter delivered
//!   into Junk is not reported.
//! - The message is found at the source by Message-ID (in the folder it was
//!   fetched from or last moved to, else in Gmail's All Mail), so mail
//!   without one is not reported.
//! - No loop: the reported message reappears in the source's spam folder
//!   with a new UID, and the spam fetch skips it because the ledger has its
//!   Message-ID.

use std::collections::HashMap;

use super::cycle::folder_for;
use super::deliver::Role;
use super::{codes, now, FetchError, FetchService};
use crate::db;
use crate::db::fetch_accounts::SpamChange;

/// Only mail fetched within this many days is reported.
pub const REPORT_DAYS: i64 = 90;

impl FetchService {
    /// Report the moves into and out of Junk since the last look.
    pub async fn report_spam_changes(&self, user_hash: &str) {
        let since = now() - REPORT_DAYS * 86400;
        let changes = match db::pool::with_user_db(&self.db, user_hash, move |c| db::fetch_accounts::spam_changes(c, since)).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "Other accounts: could not look for spam moves");
                return;
            }
        };
        let mut by_account: HashMap<i64, Vec<SpamChange>> = HashMap::new();
        for c in changes {
            by_account.entry(c.account_id).or_default().push(c);
        }
        for (id, changes) in by_account {
            match self.report_account(user_hash, id, &changes).await {
                Ok(()) => {}
                // The login's own mailbox (MAIL_PROXY_*): nothing was fetched
                // from it to report, and moving its mail would act on the very
                // mail shown here.
                Err(e) if e.code == codes::OWN_MAILBOX => {}
                // Left for the next look.
                Err(e) => tracing::warn!(account = id, error = %e, "Other accounts: spam report failed"),
            }
        }
    }

    #[allow(unreachable_code, unused_variables)]
    pub(super) async fn report_account(&self, user_hash: &str, id: i64, changes: &[SpamChange]) -> Result<(), FetchError> {
        // Read-only contract: never move a customer message to the source's spam folder.
        if super::is_read_only() {
            return Ok(());
        }
        let lock = self.account_lock(user_hash, id);
        let _one = lock.lock().await;
        let account = self.load_fetchable(user_hash, id).await?;
        let login = self.login_for(user_hash, &account).await?;
        let mut session = self.connector.connect(&login).await?;
        let result = async {
            let folders = session.list_folders().await?;
            let spam = folder_for(&folders, Role::Spam)
                .ok_or_else(|| FetchError::new(codes::FOLDER_MISSING, "The other account has no spam folder"))?;
            let inbox = folder_for(&folders, Role::Inbox).unwrap_or_else(|| "INBOX".into());
            let all = folders.iter().find(|f| f.has("\\All") && !f.has("\\Noselect")).map(|f| f.name.clone());
            for c in changes {
                let (state, target) = if c.to_spam { ("spam", &spam) } else { ("ham", &inbox) };
                // An ID that cannot be searched for safely (rows from before the
                // check) is skipped for good, not retried every minute.
                if !crate::imap::parse::safe_message_id(&c.message_id) {
                    tracing::warn!(account = id, "Other accounts: Message-ID not safe to search for, spam report skipped");
                    let (ledger_id, state) = (c.ledger_id, state.to_string());
                    db::pool::with_user_db(&self.db, user_hash, move |conn| db::fetch_accounts::set_local_state(conn, ledger_id, &state))
                        .await
                        .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?;
                    continue;
                }
                // Look where it was fetched from / last put, then in All Mail.
                let mut found = None;
                for folder in std::iter::once(&c.remote_folder).chain(all.iter()) {
                    session.select(folder).await?;
                    let uids = session.search_message_id(&c.message_id).await?;
                    if !uids.is_empty() {
                        found = Some((folder.clone(), uids));
                        break;
                    }
                }
                let place = match found {
                    // Already there (e.g. moved back at the source too).
                    Some((folder, uids)) if &folder == target => Some((folder, uids[0], 0)),
                    Some((folder, uids)) => {
                        session.select(&folder).await?;
                        session.move_to(&uids, target).await?;
                        let sel = session.select(target).await?;
                        let uid = session.search_message_id(&c.message_id).await?.last().copied().unwrap_or(0);
                        tracing::info!(account = id, to_spam = c.to_spam, "Other accounts: reported to the source");
                        Some((target.clone(), uid, sel.uid_validity))
                    }
                    None => {
                        tracing::info!(account = id, "Other accounts: message to report is gone at the source");
                        None
                    }
                };
                let (ledger_id, state) = (c.ledger_id, state.to_string());
                db::pool::with_user_db(&self.db, user_hash, move |conn| match place {
                    Some((folder, uid, validity)) => db::fetch_accounts::set_remote_place(conn, ledger_id, &folder, uid, validity, &state),
                    None => db::fetch_accounts::set_local_state(conn, ledger_id, &state),
                })
                .await
                .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?;
            }
            Ok(())
        }
        .await;
        session.logout().await;
        result
    }
}
