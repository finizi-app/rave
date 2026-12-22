//! Background fetching: one task per (user, account, remote folder).
//!
//! Each task logs in, fetches what is new, then IDLEs in the folder until
//! the server reports news or the check is due (FETCH_POLL_MINUTES, 5 by
//! default: the poll that catches what IDLE missed, and the only check on
//! servers without IDLE) and fetches again; IDLE itself is renewed at least
//! every 25 minutes (`remote::IDLE_RENEW`). A dropped connection is
//! reconnected with backoff (5 s doubling to 10 min, starting over only
//! after a session that held for 2 minutes or a whole IDLE; a rejected
//! login waits 30 minutes so the other server does not lock the account).
//!
//! A supervisor checks every minute that the tasks of every user with
//! accounts are running with the current settings, and starts the daily
//! cleanup of accounts that have one. After each run of the inbox, deletions
//! here are mirrored to the source when the account has that on (`mirror`). Users with accounts are found once at
//! startup (one look at each database) and added when they save an account.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::cycle;
use super::deliver::Role;
use super::import;
use super::{codes, FetchError, FetchService};
use crate::db;

use super::remote::DEFAULT_POLL;
const TICK: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(600);
const AUTH_RETRY: Duration = Duration::from_secs(30 * 60);
/// Daily, the first a day after the setting was saved (time to preview).
const CLEANUP_EVERY: i64 = 24 * 3600;
/// After a run that stopped at `cleanup::MAX_PER_RUN`: the rest an hour later,
/// so a large archive is worked off in hours, not weeks.
const CLEANUP_CAPPED_AGAIN: i64 = 3600;

/// Whether the cleanup at the source is due: a day after the last run (or
/// after the setting was saved), an hour when the last run was capped.
fn cleanup_due(now: i64, last_at: Option<i64>, last_moved: Option<u32>, updated_at: i64) -> bool {
    let since = last_at.unwrap_or(0).max(updated_at);
    let capped = last_at.is_some_and(|at| at >= updated_at)
        && last_moved.is_some_and(|m| m as usize >= super::cleanup::MAX_PER_RUN);
    now - since >= if capped { CLEANUP_CAPPED_AGAIN } else { CLEANUP_EVERY }
}

/// A failed attempt of a folder task, for the Activity log.
#[derive(Debug, Clone)]
pub(super) struct FailedAttempt {
    pub(super) error: FetchError,
    /// The remote folder, if it was listed by then.
    pub(super) folder: Option<String>,
    /// When it failed, and when it is tried again.
    pub(super) at: i64,
    pub(super) retry_at: i64,
}

/// How a folder task's last attempts went: whether the last one failed (the
/// next run that works is a retry), a dropped connection held back from
/// the Activity log until its retry shows whether it was more than a blip,
/// and how long the current session has been working.
#[derive(Debug, Default)]
pub(super) struct RetryState {
    pub(super) failed: bool,
    pub(super) dropped: Option<FailedAttempt>,
    /// When the current session got in (folders listed).
    pub(super) up_since: Option<i64>,
    /// The current session went through a whole IDLE (or poll wait).
    pub(super) idled: bool,
}

/// How long a session must work before its failure starts the backoff over.
const STABLE_SESSION: i64 = 2 * 60;

impl RetryState {
    /// Whether the session that just failed had been working: up for
    /// `STABLE_SESSION`, or through a whole IDLE. Then its failure starts
    /// the backoff over; a session that fails right after getting in keeps
    /// it growing, or a server that lets Rave in and drops it at once would
    /// be logged into every 5 seconds.
    pub(super) fn held(&self, now: i64) -> bool {
        !self.failed && (self.idled || self.up_since.is_some_and(|t| now - t >= STABLE_SESSION))
    }
}

struct AccountTasks {
    /// The account's `updated_at` the tasks were started with.
    version: i64,
    handles: Vec<JoinHandle<()>>,
}

#[derive(Default)]
pub struct Workers {
    pub(super) users: Mutex<HashSet<String>>,
    tasks: Mutex<HashMap<(String, i64), AccountTasks>>,
    cleaning: Mutex<HashSet<(String, i64)>>,
    backfilling: Mutex<HashSet<(String, i64)>>,
    imports: Mutex<HashMap<(String, i64), ImportTask>>,
    /// Mirroring deletions failed: (try again at, the wait that was used).
    pub(super) mirror_retry: Mutex<HashMap<(String, i64), (i64, i64)>>,
    /// Batches removing imported mail at the source (`source_cleanup`).
    pub(super) source_cleanups: Mutex<HashMap<(String, i64), super::source_cleanup::Task>>,
}

/// A running import (see `import`): stopped through `stop` + `wake`.
struct ImportTask {
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
    handle: JoinHandle<()>,
}

/// Find the users with accounts and start the supervisor.
pub async fn start(svc: Arc<FetchService>, data_dir: &str) {
    for user in db::pool::users_with_db(data_dir) {
        if db::pool::with_user_db(&svc.db, &user, |c| Ok(db::fetch_accounts::has_enabled(c))).await.unwrap_or(false) {
            svc.workers.users.lock().unwrap().insert(user);
        }
    }
    tracing::info!(users = svc.workers.users.lock().unwrap().len(), "Other accounts: fetching started");
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        loop {
            interval.tick().await;
            svc.supervise().await;
        }
    });
}

impl FetchService {
    /// The user's accounts changed: bring their tasks in line now.
    pub async fn accounts_changed(self: &Arc<Self>, user_hash: &str) {
        self.workers.users.lock().unwrap().insert(user_hash.to_string());
        self.supervise_user(user_hash).await;
    }

    async fn supervise(self: &Arc<Self>) {
        let users: Vec<String> = self.workers.users.lock().unwrap().iter().cloned().collect();
        for user in users {
            self.supervise_user(&user).await;
            self.report_spam_changes(&user).await;
        }
    }

    /// Stop fetching for a user (see `crate::users::shutdown`): their tasks
    /// are aborted and returned, to wait for them. The supervisor leaves the
    /// user alone until they save an account again.
    pub fn stop_user(&self, user_hash: &str) -> Vec<JoinHandle<()>> {
        self.workers.users.lock().unwrap().remove(user_hash);
        let mut handles = Vec::new();
        self.workers.tasks.lock().unwrap().retain(|(u, _), t| {
            if u != user_hash {
                return true;
            }
            t.handles.iter().for_each(JoinHandle::abort);
            handles.append(&mut t.handles);
            false
        });
        self.workers.imports.lock().unwrap().retain(|(u, _), t| {
            if u != user_hash {
                return true;
            }
            t.handle.abort();
            false
        });
        self.workers.source_cleanups.lock().unwrap().retain(|(u, _), t| {
            if u != user_hash {
                return true;
            }
            t.abort();
            false
        });
        self.forget_session(user_hash);
        self.account_locks.lock().unwrap().retain(|(u, _), _| u != user_hash);
        self.tokens.forget_user(user_hash);
        handles
    }

    /// Whether a fetch task runs for the user.
    #[cfg(test)]
    pub fn has_tasks(&self, user_hash: &str) -> bool {
        self.workers.tasks.lock().unwrap().keys().any(|(u, _)| u == user_hash)
    }

    async fn supervise_user(self: &Arc<Self>, user_hash: &str) {
        if self.db.gate().is_closed(user_hash) {
            self.stop_user(user_hash);
            return;
        }
        let accounts = match db::pool::with_user_db(&self.db, user_hash, db::fetch_accounts::list_accounts).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(error = %e, "Other accounts: could not read the accounts");
                return;
            }
        };
        // Imports run whether or not the account fetches new mail.
        let jobs = db::pool::with_user_db(&self.db, user_hash, db::fetch_import::list_jobs).await.unwrap_or_default();
        for job in jobs.iter().filter(|j| j.state == db::fetch_import::state::RUNNING) {
            if accounts.iter().any(|a| a.id == job.account_id) {
                self.ensure_import(user_hash, job.account_id, crate::activity_log::trigger::RESUME);
            }
        }
        // So do batches removing imported mail at the source.
        let cleaning = db::pool::with_user_db(&self.db, user_hash, db::import_cleanup::running).await.unwrap_or_default();
        for id in &cleaning {
            if accounts.iter().any(|a| a.id == *id) {
                self.ensure_source_cleanup(user_hash, *id);
            }
        }
        let importing = jobs.iter().any(|j| j.state == db::fetch_import::state::RUNNING) || !cleaning.is_empty();
        let enabled: Vec<_> = accounts.into_iter().filter(|a| a.enabled && !self.is_own_mailbox(&a.local_login, &a.username)).collect();
        let wanted: HashMap<i64, i64> = enabled.iter().map(|a| (a.id, a.updated_at)).collect();
        {
            let mut tasks = self.workers.tasks.lock().unwrap();
            tasks.retain(|(u, id), t| {
                let keep = u != user_hash || wanted.get(id) == Some(&t.version) && t.handles.iter().all(|h| !h.is_finished());
                if !keep {
                    t.handles.iter().for_each(JoinHandle::abort);
                }
                keep
            });
        }
        if enabled.is_empty() {
            if !importing {
                self.workers.users.lock().unwrap().remove(user_hash);
            }
            return;
        }
        for account in &enabled {
            let key = (user_hash.to_string(), account.id);
            if !self.workers.tasks.lock().unwrap().contains_key(&key) {
                let wake = Arc::new(Notify::new());
                let mut roles = vec![Role::Inbox];
                if account.fetch_spam {
                    roles.push(Role::Spam);
                }
                let handles = roles
                    .into_iter()
                    .map(|role| {
                        let svc = Arc::clone(self);
                        let (user, id, wake) = (user_hash.to_string(), account.id, Arc::clone(&wake));
                        tokio::spawn(async move { svc.folder_task(user, id, role, wake).await })
                    })
                    .collect();
                self.workers.tasks.lock().unwrap().insert(key, AccountTasks { version: account.updated_at, handles });
            }
            if account.backfill_days.is_some() {
                self.spawn_backfill(user_hash, account.id);
            }
            if let Some(days) = account.cleanup_days
                && cleanup_due(super::now(), account.last_cleanup_at, account.last_cleanup_moved, account.updated_at)
            {
                self.spawn_cleanup(user_hash, account.id, days);
            }
        }
    }

    /// Existing mail was asked for: fetch the whole account once (which then
    /// clears the request). Retried by the supervisor until it succeeds.
    fn spawn_backfill(self: &Arc<Self>, user_hash: &str, id: i64) {
        let key = (user_hash.to_string(), id);
        if !self.workers.backfilling.lock().unwrap().insert(key.clone()) {
            return;
        }
        let svc = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(e) = svc.fetch_now_as(&key.0, id, crate::activity_log::trigger::SETTINGS).await {
                tracing::warn!(account = id, error = %e, "Other accounts: fetching existing mail failed");
            }
            svc.workers.backfilling.lock().unwrap().remove(&key);
        });
    }

    fn spawn_cleanup(self: &Arc<Self>, user_hash: &str, id: i64, days: u32) {
        let key = (user_hash.to_string(), id);
        if !self.workers.cleaning.lock().unwrap().insert(key.clone()) {
            return;
        }
        let svc = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(e) = svc.cleanup_now_as(&key.0, id, Some(days), true, crate::activity_log::trigger::SCHEDULE).await {
                tracing::warn!(account = id, error = %e, "Other accounts: daily cleanup failed");
                // Try again in a day, not every minute.
                let at = super::now();
                let _ = db::pool::with_user_db(&svc.db, &key.0, move |c| db::fetch_accounts::set_cleanup_result(c, id, at, 0)).await;
            }
            svc.workers.cleaning.lock().unwrap().remove(&key);
        });
    }

    /// Start an account's import (or resume it): a stopped or finished one
    /// runs from where it stood. One per user.
    pub async fn import_start(self: &Arc<Self>, user_hash: &str, id: i64) -> Result<(), FetchError> {
        self.import_start_with(user_hash, id, None).await
    }

    /// `import_start`; with `folders` (the source folders and whether each is
    /// chosen, and the prefix here) the job becomes a folders import (#97).
    pub async fn import_start_with(
        self: &Arc<Self>,
        user_hash: &str,
        id: i64,
        folders: Option<db::fetch_import::FolderChoices>,
    ) -> Result<(), FetchError> {
        self.load_fetchable(user_hash, id).await?;
        let now = super::now();
        // Looked at and started under the write lock: two starts at once
        // do not both find no other import running.
        let started = db::pool::with_user_db(&self.db, user_hash, move |c| {
            db::write_atomic(c, |c| {
                if db::fetch_import::running(c)?.is_some_and(|other| other != id) {
                    return Ok(false);
                }
                if let Some(choices) = &folders {
                    db::fetch_import::set_kind(c, id, Some(choices), now)?;
                }
                db::fetch_import::start(c, id, now)?;
                Ok(true)
            })
        })
        .await
        .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?;
        if !started {
            return Err(FetchError::new(codes::IMPORT_BUSY, "Another account is being imported; one at a time"));
        }
        self.workers.users.lock().unwrap().insert(user_hash.to_string());
        // A task still winding down from a Stop is replaced.
        if let Some(old) = self.workers.imports.lock().unwrap().remove(&(user_hash.to_string(), id)) {
            old.handle.abort();
        }
        self.ensure_import(user_hash, id, crate::activity_log::trigger::MANUAL);
        Ok(())
    }

    /// Stop an account's import; what was imported stays.
    pub async fn import_stop(&self, user_hash: &str, id: i64) -> Result<(), FetchError> {
        let now = super::now();
        db::pool::with_user_db(&self.db, user_hash, move |c| match db::fetch_import::get_job(c, id)? {
            Some(j) if j.state == db::fetch_import::state::RUNNING => db::fetch_import::set_state(c, id, db::fetch_import::state::STOPPED, now),
            _ => Ok(()),
        })
        .await
        .map_err(|e| FetchError::new(codes::PROTOCOL, &e))?;
        if let Some(t) = self.workers.imports.lock().unwrap().get(&(user_hash.to_string(), id)) {
            t.stop.store(true, Ordering::Relaxed);
            t.wake.notify_one();
        }
        Ok(())
    }

    /// Whether an import task runs for the account.
    #[cfg(test)]
    pub fn importing(&self, user_hash: &str, id: i64) -> bool {
        self.workers.imports.lock().unwrap().get(&(user_hash.to_string(), id)).is_some_and(|t| !t.handle.is_finished())
    }

    fn ensure_import(self: &Arc<Self>, user_hash: &str, id: i64, trigger: &'static str) {
        let key = (user_hash.to_string(), id);
        let mut imports = self.workers.imports.lock().unwrap();
        if imports.get(&key).is_some_and(|t| !t.handle.is_finished()) {
            return;
        }
        let (stop, wake) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
        let svc = Arc::clone(self);
        let (user, s, w) = (user_hash.to_string(), Arc::clone(&stop), Arc::clone(&wake));
        let handle = tokio::spawn(async move { svc.import_task(user, id, s, w, trigger).await });
        imports.insert(key, ImportTask { stop, wake, handle });
    }

    /// Run an import until it is done, stopped or fails, waiting where it
    /// says (started by `trigger`; runs after a wait resume it).
    async fn import_task(self: Arc<Self>, user: String, id: i64, stop: Arc<AtomicBool>, wake: Arc<Notify>, trigger: &'static str) {
        let mut rs = import::RunState::default();
        let mut trigger = trigger;
        let mut last_wait: Option<&'static str> = None;
        loop {
            if self.db.gate().is_closed(&user) || stop.load(Ordering::Relaxed) {
                return;
            }
            let counts = || db::pool::with_user_db(&self.db, &user, move |c| db::fetch_import::counts(c, id));
            let before = counts().await.unwrap_or_default();
            let out = import::run_once(&self, &user, id, &import::SystemClock, &mut rs, &stop).await;
            let after = counts().await.unwrap_or_default();
            self.log_import(&user, id, trigger, &out, (&before, &after), &mut last_wait).await;
            trigger = crate::activity_log::trigger::RESUME;
            match out {
                import::Outcome::Wait { until, reason } => {
                    let now = super::now();
                    let _ = db::pool::with_user_db(&self.db, &user, move |c| db::fetch_import::set_wait(c, id, Some(until), Some(reason), now)).await;
                    let secs = (until - now).clamp(1, 24 * 3600) as u64;
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(secs)) => {}
                        _ = wake.notified() => {}
                    }
                }
                _ => return,
            }
        }
    }

    /// The Activity log's entry of a run of an import: what it brought and
    /// how it ended. Waits that bring nothing are logged once per reason in
    /// a row (a daily budget is not a new entry every check).
    async fn log_import(
        &self,
        user: &str,
        id: i64,
        trigger: &'static str,
        out: &import::Outcome,
        (before, after): (&db::fetch_import::Counts, &db::fetch_import::Counts),
        last_wait: &mut Option<&'static str>,
    ) {
        use crate::activity_log::{self as log, kind, outcome};
        use crate::db::activity_log::NewEntry;
        let processed = after.processed.saturating_sub(before.processed);
        if let import::Outcome::Wait { reason, .. } = out {
            if processed == 0 && *last_wait == Some(*reason) {
                return;
            }
            *last_wait = Some(*reason);
        } else {
            *last_wait = None;
        }
        let Ok(account) = self.load(user, id).await else { return };
        let job = db::pool::with_user_db(&self.db, user, move |c| db::fetch_import::get_job(c, id)).await.ok().flatten();
        let delta = serde_json::json!({
            "processed": processed,
            "imported": after.imported.saturating_sub(before.imported),
            "already_here": after.already_here.saturating_sub(before.already_here),
            "deleted_here": after.deleted_here.saturating_sub(before.deleted_here),
            "drafts": after.drafts.saturating_sub(before.drafts),
            "deleted_at_source": after.deleted_at_source.saturating_sub(before.deleted_at_source),
            "too_large": after.too_large.saturating_sub(before.too_large),
            "failed": after.failed.saturating_sub(before.failed),
        });
        let policy = serde_json::json!({
            "import": job.as_ref().and_then(|j| j.kind.clone()).unwrap_or_else(|| "gmail".into()),
            "daily_mb": self.import_daily_bytes / (1024 * 1024),
        });
        let mut entry = log::account_entry(&account, kind::IMPORT, trigger, outcome::OK);
        entry.details = serde_json::json!({ "counts": delta, "total": after, "policy": policy });
        let entry = match out {
            import::Outcome::Done => entry,
            import::Outcome::Stopped => NewEntry { outcome: outcome::STOPPED.into(), ..entry },
            import::Outcome::Failed(e) => log::failed(entry, e),
            import::Outcome::Wait { until, reason } => {
                let mut entry = NewEntry { outcome: outcome::WAITING.into(), ..entry };
                entry.retry_at = Some(*until);
                entry.details["wait"] = serde_json::json!(reason);
                entry
            }
        };
        log::record(&self.db, user, entry).await;
    }

    /// How long a folder task waits for the user's login here before trying
    /// again (it logs in at the source each time): the check interval, but
    /// never more often than `DEFAULT_POLL`, so a short FETCH_POLL_MINUTES
    /// does not log in at the source every minute while there is no login.
    fn needs_login_retry(&self) -> Duration {
        self.poll.map_or(DEFAULT_POLL, |p| p.max(DEFAULT_POLL))
    }

    /// Keep one remote folder of an account fetched.
    async fn folder_task(self: Arc<Self>, user: String, id: i64, role: Role, wake: Arc<Notify>) {
        let mut backoff = Duration::from_secs(5);
        // The remote folder, once listed; how the last attempts went.
        let mut folder: Option<String> = None;
        let mut state = RetryState::default();
        loop {
            // Started just as the user was shut down: let it go.
            if self.db.gate().is_closed(&user) {
                return;
            }
            let (wait, error) = match self.watch_folder(&user, id, role, &wake, &mut folder, &mut state).await {
                Ok(()) => return,
                Err(e) if e.is_auth() => (AUTH_RETRY, e),
                Err(e) if e.code == codes::NEEDS_LOGIN => (self.needs_login_retry(), e),
                Err(e) => {
                    // A failure after a session that held starts the backoff over.
                    if state.held(super::now()) {
                        backoff = Duration::from_secs(5);
                    }
                    (backoff, e)
                }
            };
            let now = super::now();
            let attempt = FailedAttempt { error, folder: folder.clone(), at: now, retry_at: now + wait.as_secs() as i64 };
            self.note_fetch_failure(&user, id, role, attempt, &mut state).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = wake.notified() => {}
            }
        }
    }

    /// A failed automatic fetch for the Activity log. The connection
    /// dropping after runs that worked is held back: the retry that picks it
    /// up again logs one `recovered` entry instead (`log_retry`). Anything
    /// else, or the retry failing too, logs the failure (the held one first,
    /// at its own time).
    pub(super) async fn note_fetch_failure(&self, user: &str, id: i64, role: Role, attempt: FailedAttempt, state: &mut RetryState) {
        let first = !state.failed;
        state.failed = true;
        if first && state.dropped.is_none() && crate::activity_log::is_dropped_connection(&attempt.error) {
            state.dropped = Some(attempt);
            return;
        }
        if let Some(d) = state.dropped.take() {
            self.log_fetch_failure(user, id, role, &d).await;
        }
        self.log_fetch_failure(user, id, role, &attempt).await;
    }

    /// The Activity log's entry of a failed automatic fetch, at the time it
    /// failed, with the time it is tried again (a failure that repeats adds
    /// to the last entry). Before the folder is known it is the account's
    /// connection that failed: logged once, by the inbox's task.
    async fn log_fetch_failure(&self, user: &str, id: i64, role: Role, attempt: &FailedAttempt) {
        use crate::activity_log::{self as log, kind, trigger};
        if attempt.folder.is_none() && role != Role::Inbox {
            return;
        }
        let Ok(account) = self.load(user, id).await else { return };
        let mut entry = log::failed(log::account_entry(&account, kind::FETCH, trigger::AUTO, ""), &attempt.error);
        entry.folder = attempt.folder.clone();
        entry.retry_at = Some(attempt.retry_at);
        log::record_repeat_at(&self.db, user, entry, attempt.at).await;
    }

    /// The Activity log's entry of the first run that worked after a
    /// failure: `recovered` when it picks up a dropped connection within
    /// `RECOVER_WINDOW`; else the held failure (if any) and the retry. A
    /// retry that found nothing new is folded into the row of the same
    /// retry before (`note_repeat`): a server that keeps dropping Rave right
    /// after letting it in is one row of reconnects, not one a cycle.
    pub(super) async fn log_retry(&self, user: &str, account: &db::fetch_accounts::FetchAccount, role: Role, run: &Result<super::cycle::AccountRun, FetchError>, folder: &str, state: &mut RetryState) {
        use crate::activity_log::{self as log, trigger, RECOVER_WINDOW};
        state.failed = false;
        let now = super::now();
        let entry = self.fetch_entry(account, trigger::RETRY, Some(folder), run);
        let entry = match state.dropped.take() {
            Some(d) if run.is_ok() && now - d.at <= RECOVER_WINDOW => log::recovered(entry, &d.error, d.at),
            d => {
                if let Some(d) = d {
                    self.log_fetch_failure(user, account.id, role, &d).await;
                }
                entry
            }
        };
        if run.as_ref().is_ok_and(|(report, _)| report.is_quiet()) {
            log::record_repeat_at(&self.db, user, entry, now).await;
        } else {
            log::record(&self.db, user, entry).await;
        }
    }

    /// Connect and fetch until something fails. `Ok` when the account is
    /// gone or no longer has this folder. `folder` is set to the remote
    /// folder once listed; the first run after a failure (`state.failed`) is a
    /// retry, logged even when it finds nothing (`log_retry`, which also
    /// settles a held-back dropped connection).
    async fn watch_folder(&self, user: &str, id: i64, role: Role, wake: &Notify, folder: &mut Option<String>, state: &mut RetryState) -> Result<(), FetchError> {
        let account = match self.load(user, id).await {
            Ok(a) if a.enabled && !self.is_own_mailbox(&a.local_login, &a.username) => a,
            _ => return Ok(()),
        };
        state.up_since = None;
        state.idled = false;
        let fail = |e: FetchError| async move {
            tracing::warn!(account = id, role = role.as_str(), error = %e, "Other accounts: fetch failed");
            self.record(user, id, Err(e.clone())).await;
            e
        };
        let login = match self.login_for(user, &account).await {
            Ok(l) => l,
            Err(e) => return Err(fail(e).await),
        };
        let mut session = match self.connector.connect(&login).await {
            Ok(s) => s,
            Err(e) => return Err(fail(e).await),
        };
        let folders = match session.list_folders().await {
            Ok(f) => f,
            Err(e) => return Err(fail(e).await),
        };
        state.up_since = Some(super::now());
        let Some(name) = cycle::folder_for(&folders, role) else {
            session.logout().await;
            return Ok(());
        };
        *folder = Some(name.clone());
        loop {
            if self.db.gate().is_closed(user) {
                session.logout().await;
                return Ok(());
            }
            let trigger = if state.failed { crate::activity_log::trigger::RETRY } else { crate::activity_log::trigger::AUTO };
            let (result, account) = {
                let lock = self.account_lock(user, id);
                let _one = lock.lock().await;
                let mut account = self.load(user, id).await?;
                // Existing mail (backfill) is fetched by a run of the whole
                // account (`accounts_changed`), which then clears the request.
                account.backfill_days = None;
                let fetched = cycle::fetch_folder(self, user, &account, session.as_mut(), role, &name).await;
                // Deletions here go to the source on the inbox's runs; the
                // folder is selected again for IDLE.
                let result = if fetched.is_ok() && role == Role::Inbox && account.mirror_deletes != db::fetch_accounts::mirror::OFF {
                    self.mirror_after_fetch(user, &account, session.as_mut(), crate::activity_log::trigger::AUTO).await;
                    session.select(&name).await.and(fetched)
                } else {
                    fetched
                };
                (result, account)
            };
            match result {
                Ok(report) => {
                    if report.fetched > 0 {
                        tracing::info!(account = id, role = role.as_str(), fetched = report.fetched, "Other accounts: fetched");
                    }
                    self.record(user, id, Ok(())).await;
                    // Uneventful automatic checks are summed up per hour;
                    // the rest (and a retry that worked) get an entry.
                    if report.is_quiet() && !state.failed {
                        crate::activity_log::record_quiet(&self.db, user, &account, &name).await;
                    } else {
                        let folders = vec![(name.clone(), report.clone())];
                        let run = Ok((report, folders));
                        if state.failed {
                            self.log_retry(user, &account, role, &run, &name, state).await;
                        } else {
                            self.log_fetch(user, &account, trigger, Some(&name), &run).await;
                        }
                    }
                    state.failed = false;
                }
                Err(e) => {
                    session.logout().await;
                    return Err(fail(e).await);
                }
            }
            if let Err(e) = session.idle(self.poll, wake).await {
                return Err(fail(e).await);
            }
            state.idled = true;
        }
    }
}

#[cfg(test)]
mod cleanup_due_tests {
    use super::{cleanup_due, CLEANUP_CAPPED_AGAIN, CLEANUP_EVERY};
    use crate::fetch::cleanup::MAX_PER_RUN;

    const SAVED: i64 = 1_000_000;

    #[test]
    fn the_first_run_waits_a_day_after_saving() {
        assert!(!cleanup_due(SAVED + CLEANUP_EVERY - 1, None, None, SAVED));
        assert!(cleanup_due(SAVED + CLEANUP_EVERY, None, None, SAVED));
    }

    #[test]
    fn a_capped_run_continues_an_hour_later() {
        let last = SAVED + CLEANUP_EVERY;
        let max = Some(MAX_PER_RUN as u32);
        assert!(!cleanup_due(last + CLEANUP_CAPPED_AGAIN - 1, Some(last), max, SAVED));
        assert!(cleanup_due(last + CLEANUP_CAPPED_AGAIN, Some(last), max, SAVED));
    }

    #[test]
    fn a_run_below_the_cap_waits_a_day() {
        let last = SAVED + CLEANUP_EVERY;
        assert!(!cleanup_due(last + CLEANUP_CAPPED_AGAIN, Some(last), Some(271), SAVED));
        assert!(cleanup_due(last + CLEANUP_EVERY, Some(last), Some(271), SAVED));
    }

    #[test]
    fn saving_the_setting_again_restarts_the_day() {
        // Capped run, then the setting is changed: preview time again.
        let last = SAVED + CLEANUP_EVERY;
        let resaved = last + 10;
        let max = Some(MAX_PER_RUN as u32);
        assert!(!cleanup_due(resaved + CLEANUP_CAPPED_AGAIN, Some(last), max, resaved));
        assert!(cleanup_due(resaved + CLEANUP_EVERY, Some(last), max, resaved));
    }
}


#[cfg(test)]
mod backoff_tests {
    use super::{RetryState, STABLE_SESSION};

    /// Only a session that held (two minutes, or a whole IDLE) starts the
    /// backoff over; one that fails right after getting in keeps it growing.
    #[test]
    fn the_backoff_starts_over_only_after_a_session_that_held() {
        let now = 1_000_000;
        let fresh = RetryState { up_since: Some(now - 5), ..RetryState::default() };
        assert!(!fresh.held(now));
        let up = RetryState { up_since: Some(now - STABLE_SESSION), ..RetryState::default() };
        assert!(up.held(now));
        let idled = RetryState { up_since: Some(now - 5), idled: true, ..RetryState::default() };
        assert!(idled.held(now));
        assert!(!RetryState::default().held(now), "never got in");
        let retrying = RetryState { failed: true, up_since: Some(now - STABLE_SESSION), ..RetryState::default() };
        assert!(!retrying.held(now), "its run failed: still the same outage");
    }
}

#[cfg(test)]
mod poll_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::Notify;

    use super::DEFAULT_POLL;
    use crate::db;
    use crate::db::fetch_accounts::{self as fa, AccountFields};
    use crate::fetch::deliver::Role;
    use crate::fetch::fake::{service, FakeRemote};
    use crate::imap::client::ImapCredentials;

    const USER: &str = "ab12cd";

    /// The IDLE of a folder task with `poll` as the check interval: what
    /// the other server was asked to wait for.
    async fn idle_check(poll: Option<Duration>) -> Option<Duration> {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_str().unwrap().to_string();
        crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
        let db = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
        let remote = FakeRemote::new();
        let mut svc = service(db, remote.clone(), None);
        svc.poll = poll;
        svc.note_session(USER, ImapCredentials { host: "mail.here".into(), port: 993, tls: true, email: "anna@here".into(), password: "pw".into() });
        let f = AccountFields {
            name: "Other".into(),
            host: "imap.example.com".into(),
            port: 993,
            security: "tls".into(),
            username: "anna@example.com".into(),
            auth: "password".into(),
            fetch_spam: false,
            enabled: true,
            apply_filters: true,
            cleanup_days: None,
            backfill_days: None,
            local_login: "anna@here".into(),
            deliver_folder: None,
            mirror_deletes: None,
        };
        let seal = svc.sealer(USER);
        let created = crate::fetch::now() - 3600;
        let id = db::pool::with_user_db(&svc.db, USER, move |c| fa::insert_account_sealed(c, &f, |id| seal(id, b"secret"), created)).await.unwrap();
        let svc = Arc::new(svc);
        let task = tokio::spawn(Arc::clone(&svc).folder_task(USER.into(), id, Role::Inbox, Arc::new(Notify::new())));
        let started = std::time::Instant::now();
        let check = loop {
            if let Some(c) = remote.state.lock().unwrap().idles.first() {
                break *c;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "the task never got to IDLE");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        task.abort();
        check
    }

    /// FETCH_POLL_MINUTES reaches the IDLE of the folder tasks.
    #[tokio::test]
    async fn the_check_interval_reaches_the_idle() {
        assert_eq!(idle_check(Some(DEFAULT_POLL)).await, Some(DEFAULT_POLL));
        assert_eq!(idle_check(Some(Duration::from_secs(30 * 60))).await, Some(Duration::from_secs(30 * 60)));
        assert_eq!(idle_check(None).await, None, "0: IDLE without a check");
    }

    /// A task without the user's login here tries again at the check
    /// interval, but never more often than every 5 minutes.
    #[test]
    fn the_retry_for_a_login_follows_the_interval() {
        let retry = |poll| {
            let tmp = tempfile::tempdir().unwrap();
            let db = Arc::new(db::pool::DbPoolManager::new(tmp.path().to_str().unwrap().to_string(), 2, Duration::from_secs(600), 10));
            let mut svc = service(db, FakeRemote::new(), None);
            svc.poll = poll;
            svc.needs_login_retry()
        };
        let m = |n: u64| Duration::from_secs(n * 60);
        assert_eq!(retry(Some(DEFAULT_POLL)), DEFAULT_POLL);
        assert_eq!(retry(Some(m(60))), m(60));
        assert_eq!(retry(Some(m(1))), DEFAULT_POLL);
        assert_eq!(retry(None), DEFAULT_POLL);
    }
}
