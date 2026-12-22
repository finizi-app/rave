//! Deferred deletion of a user (Administration → Users → Delete).
//!
//! Deleting disables sign-in, signs the user out and removes Rave's data at
//! once (`routes::admin::delete_user`), and marks them `deletion_pending_at`
//! in the server database. Their mail is kept for USER_DELETE_GRACE_DAYS, so
//! an administrator can still restore them. After that, the daily job here
//! purges them: all mail removed through the doveadm API, the login removed
//! from the user directory, the server database's rows dropped. Each step
//! can be repeated, so a purge cut short (a restart, the API down) is simply
//! done again by the next run: the deadline is in the database, not in memory.

use std::sync::Arc;
use std::time::Duration;

use crate::auth::password_change::ChangeError;
use crate::config::AppConfig;
use crate::db::pool::DbPoolManager;
use crate::db::server::{self, ServerDb};

use super::doveadm::{Doveadm, DoveadmError};

/// The first run comes a minute after the start (not in the way of it).
const FIRST_RUN: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(24 * 3600);
/// Who the log names for the job's purges.
pub const SCHEDULED: &str = "(scheduled)";

/// What a purge needs.
#[derive(Clone)]
pub struct PurgeCtx {
    pub config: Arc<AppConfig>,
    pub server_db: Arc<ServerDb>,
    pub db_pool_manager: Arc<DbPoolManager>,
    pub doveadm: Doveadm,
}

impl PurgeCtx {
    /// When the user directory helper and the doveadm API are both set.
    pub fn new(config: Arc<AppConfig>, server_db: Arc<ServerDb>, db_pool_manager: Arc<DbPoolManager>) -> Option<Self> {
        config.user_directory_command.as_ref()?;
        let doveadm = Doveadm::from_config(&config)?;
        Some(Self { config, server_db, db_pool_manager, doveadm })
    }
}

/// When the user's mail is purged, for a deletion at `pending_at`.
pub fn purge_at(config: &AppConfig, pending_at: i64) -> i64 {
    pending_at + i64::from(config.user_delete_grace_days) * 86_400
}

/// Why [`begin`] stopped.
#[derive(Debug)]
pub enum BeginError {
    /// The user directory refused to turn sign-in off: nothing changed.
    Directory(ChangeError),
    /// Sign-in is off, but the deletion could not be recorded (no purge).
    Mark(String),
}

/// Delete a user (Administration → Users → Delete, and a shared mailbox's
/// owner): sign-in off in the directory, the deletion recorded (the purge
/// comes after the grace period), signed out everywhere and Rave's data
/// removed now. Returns when it started (the grace period's start).
pub async fn begin(services: &crate::routes::AppServices, login: &str) -> Result<i64, BeginError> {
    let input = serde_json::json!({ "op": "disable", "username": login });
    crate::routes::admin::directory(&services.config, input).await.map_err(BeginError::Directory)?;
    let (l, hash, now) = (login.to_string(), services.config.user_hash(login), chrono::Utc::now().timestamp());
    // Sign-in is off in the directory; without the mark there is no purge.
    server::with_server_db(&services.server_db, move |c| server::mark_deletion(c, &l, &hash, now))
        .await
        .map_err(BeginError::Mark)?;
    let l = login.to_string();
    if let Err(e) = server::with_server_db(&services.server_db, move |c| {
        server::revoke_sso_invitations_for_login(c, &l, now)
    })
    .await
    {
        tracing::warn!(error = %e, "Could not revoke the deleted user's pending SSO invitations");
    }
    services.db_pool_manager.flags().set_disabled(login, true);
    // The first-run page's administrator, deleted: never one again by that
    // login (someone else may get it later).
    crate::routes::setup::forget_admin(&services.config, login);
    let ctx = crate::users::shutdown::UserServices::from_app(services);
    for hash in crate::routes::admin::user_hashes(services, login).await {
        if let Err(e) = crate::users::shutdown::delete_user_data(&ctx, &hash).await {
            tracing::error!(error = %e, "Could not remove a deleted user's Rave data");
        }
    }
    Ok(now)
}

/// Remove the user for good: mail, login, server database rows. Already
/// gone parts are skipped, so it can be run again after a failure.
pub async fn purge_user(ctx: &PurgeCtx, login: &str) -> Result<(), String> {
    // No rights left in shared mailboxes (a member's), before anything else.
    crate::shared_mailbox::on_purge(&ctx.server_db, &ctx.doveadm, login)
        .await
        .map_err(|e| format!("removing shared mailbox rights: {e}"))?;
    // The mail first: once the login is gone, doveadm cannot find it.
    match ctx.doveadm.purge_mail(login).await {
        Ok(()) | Err(DoveadmError::NoUser) => {}
        Err(e) => return Err(format!("removing the mail: {e}")),
    }
    let input = serde_json::json!({ "op": "delete", "username": login });
    match crate::routes::admin::directory(&ctx.config, input).await {
        Ok(_) | Err(ChangeError::UnknownUser) => {}
        Err(e) => return Err(format!("removing the login: {e:?}")),
    }
    let (l, data_dir, now) = (login.to_string(), ctx.config.data_dir.clone(), chrono::Utc::now().timestamp());
    let left = server::with_server_db(&ctx.server_db, move |c| {
        let left = crate::users::login_case::orphan_leftovers(c, &data_dir, &l, now)?;
        server::forget_user(c, &l)?;
        Ok(left)
    })
    .await?;
    // A shared mailbox's owner: the mailbox is gone with it.
    crate::shared_mailbox::after_purge(&ctx.server_db, login).await?;
    if !left.is_empty() {
        tracing::warn!(
            user = %login,
            directories = ?left,
            "Purged user's data directories are still in DATA_DIR (another spelling's); sign-in to that login is \
             refused until an administrator removes them"
        );
    }
    let flags = ctx.db_pool_manager.flags();
    flags.set_disabled(login, false);
    flags.set_must_change(login, false);
    tracing::info!(user = %login, "User purged");
    Ok(())
}

/// Purge everyone whose grace period ended by `now`. Returns how many were
/// purged; a failure is logged and tried again on the next run.
pub async fn run_due(ctx: &PurgeCtx, now: i64) -> usize {
    let cutoff = now - i64::from(ctx.config.user_delete_grace_days) * 86_400;
    let due = match server::with_server_db(&ctx.server_db, move |c| server::pending_deletions(c, Some(cutoff))).await {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(error = %e, "Purge: could not read the pending deletions");
            return 0;
        }
    };
    let mut done = 0;
    for user in due {
        let login = user.login.to_lowercase();
        match purge_user(ctx, &login).await {
            Ok(()) => {
                done += 1;
                let l = login.clone();
                let logged = server::with_server_db(&ctx.server_db, move |c| {
                    server::log_admin_action(c, now, SCHEDULED, "purge_user", Some(&l), None)
                })
                .await;
                if let Err(e) = logged {
                    tracing::error!(error = %e, "Purge: could not write the administrators' log");
                }
            }
            Err(e) => tracing::error!(user = %login, error = %e, "Purge failed; tried again at the next run"),
        }
    }
    done
}

/// The daily job (see the module docs).
pub fn spawn(ctx: PurgeCtx) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_RUN).await;
        let mut every = tokio::time::interval(EVERY);
        loop {
            every.tick().await;
            let n = run_due(&ctx, chrono::Utc::now().timestamp()).await;
            if n > 0 {
                tracing::info!(purged = n, "Deleted users purged");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::doveadm::mock::*;
    use super::*;

    /// carol (pending since `pending_at`) and dave (not pending) on the mock
    /// API, in a passwd-file the built-in helper edits.
    struct Fixture {
        tmp: tempfile::TempDir,
        ctx: PurgeCtx,
        api: Shared,
    }

    async fn fixture(pending_at: i64, grace_days: u32) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let passwd = tmp.path().join("passwd");
        std::fs::write(&passwd, "carol@example.com:{PLAIN}x::::::nologin\ndave@example.com:{PLAIN}y::::::\n").unwrap();
        let mut state = MockState::default();
        for u in ["carol@example.com", "dave@example.com"] {
            let mut user = MockUser::default();
            let mail = tmp.path().join("vmail").join(u);
            user.folders.insert("INBOX".into(), maildir(&mail, "Maildir", &[("1.a:2,", b"x")]));
            user.folders.insert("Köp".into(), maildir(&mail, "Maildir/.K&APY-p", &[("2.b:2,", b"y")]));
            state.users.insert(u.into(), user);
        }
        let (url, api) = serve(state).await;
        let config: AppConfig = figment::Figment::new()
            .merge(("data_dir", data.to_str().unwrap()))
            .merge(("user_directory_command", helper(tmp.path(), &passwd)))
            .merge(("doveadm_api_url", url.as_str()))
            .merge(("doveadm_api_key", KEY))
            .merge(("user_delete_grace_days", grace_days))
            .extract()
            .unwrap();
        let config = Arc::new(config);
        let server_db = Arc::new(ServerDb::open(data.to_str().unwrap()).unwrap());
        server::with_server_db(&server_db, move |c| server::mark_deletion(c, "carol@example.com", "cc", pending_at))
            .await
            .unwrap();
        server::with_server_db(&server_db, |c| server::record_login(c, "dave@example.com", "dd", 1)).await.unwrap();
        let db_pool_manager =
            Arc::new(DbPoolManager::new(data.to_str().unwrap().to_string(), 2, Duration::from_secs(60), 10));
        let ctx = PurgeCtx::new(config, server_db, db_pool_manager).expect("helper and API configured");
        Fixture { tmp, ctx, api }
    }

    /// A user directory helper for the passwd-file that knows `delete`
    /// (exit 2 for a login not in it), as the built-in one answers.
    fn helper(dir: &std::path::Path, passwd: &std::path::Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("helper.sh");
        let script = format!(
            r#"#!/bin/sh
u=$(sed -n 's/.*"username":"\([^"]*\)".*/\1/p')
grep -q "^$u:" '{p}' || exit 2
grep -v "^$u:" '{p}' > '{p}.new'; mv '{p}.new' '{p}'
"#,
            p = passwd.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn passwd(f: &Fixture) -> String {
        std::fs::read_to_string(f.tmp.path().join("passwd")).unwrap()
    }

    async fn pending(f: &Fixture) -> Vec<String> {
        server::with_server_db(&f.ctx.server_db, |c| server::pending_deletions(c, None))
            .await
            .unwrap()
            .into_iter()
            .map(|u| u.login)
            .collect()
    }

    #[tokio::test]
    async fn not_purged_within_the_grace_period() {
        let f = fixture(1_000_000, 30).await;
        assert_eq!(run_due(&f.ctx, 1_000_000 + 29 * 86_400).await, 0);
        assert_eq!(pending(&f).await, ["carol@example.com"]);
        assert!(passwd(&f).contains("carol@"));
        assert_eq!(purge_at(&f.ctx.config, 1_000_000), 1_000_000 + 30 * 86_400);
    }

    #[tokio::test]
    async fn purged_after_the_grace_period_once_and_logged() {
        let f = fixture(1_000_000, 30).await;
        let now = 1_000_000 + 30 * 86_400;
        assert_eq!(run_due(&f.ctx, now).await, 1);
        // Mail, login and rows gone; dave untouched.
        {
            let st = f.api.lock().unwrap();
            assert_eq!(st.users["carol@example.com"].folders.keys().collect::<Vec<_>>(), ["INBOX"]);
            assert_eq!(st.users["dave@example.com"].folders.len(), 2);
        }
        assert!(!f.tmp.path().join("vmail/carol@example.com/Maildir/cur/1.a:2,").exists());
        assert!(f.tmp.path().join("vmail/dave@example.com/Maildir/cur/1.a:2,").exists());
        assert_eq!(passwd(&f), "dave@example.com:{PLAIN}y::::::\n");
        assert!(pending(&f).await.is_empty());
        let carol = server::with_server_db(&f.ctx.server_db, |c| server::get_user(c, "carol@example.com")).await.unwrap();
        assert!(carol.is_none());
        let log = server::with_server_db(&f.ctx.server_db, |c| server::list_admin_log(c, 10)).await.unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!((log[0].admin.as_str(), log[0].action.as_str()), (SCHEDULED, "purge_user"));
        assert_eq!(log[0].target.as_deref(), Some("carol@example.com"));
        // The next run has nothing to do.
        assert_eq!(run_due(&f.ctx, now + 86_400).await, 0);
    }

    #[tokio::test]
    async fn a_purge_cut_short_is_finished_by_the_next_run_after_a_restart() {
        let f = fixture(1_000_000, 0).await;
        // The mail and the login went, then the process stopped before the
        // rows did: the deadline is still in the database.
        f.ctx.doveadm.purge_mail("carol@example.com").await.unwrap();
        crate::routes::admin::directory(&f.ctx.config, serde_json::json!({ "op": "delete", "username": "carol@example.com" }))
            .await
            .unwrap();
        f.api.lock().unwrap().users.remove("carol@example.com");
        // A restart: the server database opened anew from its file.
        let reopened = Arc::new(ServerDb::open(&f.ctx.config.data_dir).unwrap());
        let ctx = PurgeCtx { server_db: reopened.clone(), ..f.ctx.clone() };
        assert_eq!(run_due(&ctx, 1_000_001).await, 1);
        let left = server::with_server_db(&reopened, |c| server::pending_deletions(c, None)).await.unwrap();
        assert!(left.is_empty());
    }

    #[tokio::test]
    async fn the_api_down_keeps_the_user_pending() {
        let f = fixture(1_000_000, 0).await;
        let broken = PurgeCtx { doveadm: Doveadm::with_key("http://127.0.0.1:9/doveadm/v1", KEY), ..f.ctx.clone() };
        assert_eq!(run_due(&broken, 1_000_001).await, 0);
        assert_eq!(pending(&f).await, ["carol@example.com"]);
        assert!(passwd(&f).contains("carol@"), "the login stays until the mail is gone");
    }
}
