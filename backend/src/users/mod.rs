//! Users as a whole: shutting one down (all their in-memory state, workers
//! and open files) and recording sign-ins in the server database.

pub mod deletion;
pub mod directory;
pub mod doveadm;
pub mod export;
pub mod flags;
pub mod gate;
pub mod listing;
pub mod login_case;
pub mod mail_reset;
pub mod shutdown;

use crate::db::pool::DbPoolManager;
use crate::db::server::{self, ServerDb};

/// A sign-in passed every check: note it in the server database. A failure
/// costs only the record, so it is logged, never returned.
pub(crate) async fn record_login(server_db: &ServerDb, login: &str, user_hash: &str) {
    let (login, user_hash) = (login.to_string(), user_hash.to_string());
    let now = chrono::Utc::now().timestamp();
    if let Err(e) = server::with_server_db(server_db, move |c| server::record_login(c, &login, &user_hash, now)).await {
        tracing::warn!(error = %e, "Could not record the sign-in in the server database");
    }
}

/// At start: the server database is the authority on who is disabled or
/// must change their password. A disabled user's gate is closed before any
/// worker (background watch, fetching) could start for them, and their
/// persisted sessions are not restored (see `auth::middleware`).
pub async fn load_flags(server_db: &ServerDb, db_pool_manager: &DbPoolManager) -> Result<(usize, usize), String> {
    let users = server::with_server_db(server_db, server::list_users).await?;
    let (mut disabled, mut must_change) = (0, 0);
    for u in &users {
        if u.disabled_at.is_some() {
            db_pool_manager.flags().set_disabled(&u.login, true);
            db_pool_manager.gate().close(&u.user_hash);
            disabled += 1;
        }
        if u.must_change_password {
            db_pool_manager.flags().set_must_change(&u.login, true);
            must_change += 1;
        }
    }
    Ok((disabled, must_change))
}

/// `rav-email-server server-db <command>`, for `rave-stack`. Returns the
/// exit code.
///
/// - `forget <login>`: drop the login's rows after `deluser` removed the
///   user (logged as `delete_user` by "(command line)");
/// - `purged <login>`: the same after `purge` (logged as `purge_user`);
/// - `pending [--due]`: users deleted in the web and waiting for the purge,
///   one per line: login, deleted, purged after (ISO dates, tab-separated);
///   `--due` only those whose grace period is over;
/// - `restore <login>`: no longer pending (logged as `restore_user`);
/// - `bind-host <login> <imap-host> [--port <n>] [--plain] [--force]`: the
///   data directory named by the login (made before ALLOW_CUSTOM_MAIL_SERVERS
///   bound directories to their mail server), or one bound to the host alone
///   before the port and TLS counted, belongs to the login on that server
///   (port 993 with TLS unless given; `--plain`: no TLS, port 143), so its
///   owner keeps it (`users::login_case`; logged as `bind_host`). A directory
///   with two-step verification, or one the configured server's sign-in
///   uses, needs `--force`: that server's password alone would then open it.
pub async fn server_db_cli(config: &crate::config::AppConfig, args: &[String]) -> i32 {
    let data_dir = config.data_dir.as_str();
    let usage = || {
        eprintln!(
            "usage: rav-email-server server-db forget|purged|restore <login> | pending [--due] \
             | bind-host <login> <imap-host> [--port <n>] [--plain] [--force]"
        );
        2
    };
    if args.first().map(String::as_str) == Some("bind-host") {
        let (Some(login), Some(host)) = (args.get(1), args.get(2)) else { return usage() };
        let (mut port, mut plain, mut force) = (None, false, false);
        let mut rest = args[3..].iter();
        while let Some(a) = rest.next() {
            match a.as_str() {
                "--plain" => plain = true,
                "--force" => force = true,
                "--port" => match rest.next().and_then(|p| p.parse::<u16>().ok()) {
                    Some(p) if p > 0 => port = Some(p),
                    _ => return usage(),
                },
                _ => return usage(),
            }
        }
        let port = port.unwrap_or(if plain { 143 } else { 993 });
        return bind_host_cli(config, login, host, port, !plain, force).await;
    }
    let (cmd, arg, extra) = (args.first().map(String::as_str), args.get(1), args.get(2));
    if extra.is_some() {
        return usage();
    }
    let db = || match ServerDb::open(data_dir) {
        Ok(db) => Ok(db),
        Err(e) => {
            eprintln!("server-db: {e}");
            Err(3)
        }
    };
    let now = chrono::Utc::now().timestamp();
    match (cmd, arg.map(String::as_str)) {
        (Some("pending"), due @ (None | Some("--due"))) => {
            let db = match db() {
                Ok(db) => db,
                Err(code) => return code,
            };
            let before = due.map(|_| now - i64::from(config.user_delete_grace_days) * 86_400);
            match server::with_server_db(&db, move |c| server::pending_deletions(c, before)).await {
                Ok(users) => {
                    let date = |t: i64| chrono::DateTime::from_timestamp(t, 0).unwrap_or_default().format("%Y-%m-%d").to_string();
                    for u in users {
                        let at = u.deletion_pending_at.unwrap_or_default();
                        println!("{}\t{}\t{}", u.login.to_lowercase(), date(at), date(deletion::purge_at(config, at)));
                    }
                    0
                }
                Err(e) => {
                    eprintln!("server-db: {e}");
                    3
                }
            }
        }
        (Some(cmd @ ("forget" | "purged" | "restore")), Some(login)) if !login.starts_with('-') => {
            let db = match db() {
                Ok(db) => db,
                Err(code) => return code,
            };
            // Every spelling of the login, in either LOGIN_CASE (flags and the
            // user directory compare logins without case too).
            let login = login.trim().to_lowercase();
            let cmd = cmd.to_string();
            let data_dir = config.data_dir.clone();
            let result = server::with_server_db(&db, move |c| {
                // Directories of the login still on disk (another spelling's,
                // not removed with the one sign-in used): never another
                // user's of the same login.
                let left = if cmd == "restore" {
                    Vec::new()
                } else {
                    login_case::orphan_leftovers(c, &data_dir, &login, now)?
                };
                if cmd != "restore" {
                    server::revoke_sso_invitations_for_login(c, &login, now)?;
                }
                let (n, action) = match cmd.as_str() {
                    "restore" => (server::clear_deletion(c, &login)?, "restore_user"),
                    "purged" => (server::forget_user(c, &login)?, "purge_user"),
                    _ => (server::forget_user(c, &login)?, "delete_user"),
                };
                if n > 0 || action == "delete_user" {
                    let detail = (!left.is_empty()).then(|| format!("left_behind={}", left.join(",")));
                    server::log_admin_action(c, now, "(command line)", action, Some(&login), detail.as_deref())?;
                }
                Ok((n, cmd, left))
            })
            .await;
            if let Ok((_, _, left)) = &result
                && !left.is_empty()
            {
                eprintln!(
                    "server-db: data directories of {} are still in DATA_DIR: {}. Sign-in to that login is refused \
                     until they are removed (rm -rf DATA_DIR/<directory>); `rav-email-server user-dirs <login>` lists them.",
                    args.get(1).map(String::as_str).unwrap_or_default(),
                    left.join(", ")
                );
            }
            let result = result.map(|(n, cmd, _)| (n, cmd));
            match result {
                Ok((0, cmd)) if cmd == "restore" => {
                    eprintln!("server-db: not waiting for deletion");
                    1
                }
                Ok((n, cmd)) if cmd == "restore" => {
                    println!("server-db: restored {n} row(s)");
                    0
                }
                Ok((n, _)) => {
                    println!("server-db: forgot {n} row(s)");
                    0
                }
                Err(e) => {
                    eprintln!("server-db: {e}");
                    3
                }
            }
        }
        _ => usage(),
    }
}

/// `server-db bind-host` (see `server_db_cli`).
async fn bind_host_cli(config: &crate::config::AppConfig, login: &str, host: &str, port: u16, tls: bool, force: bool) -> i32 {
    use crate::users::login_case::{CustomServer, has_any_factor, legacy_custom_host_hash};
    let login = login.trim();
    let srv = CustomServer::new(host, port, tls);
    if login.is_empty() || login.starts_with('-') || srv.host.is_empty() || srv.host.contains(char::is_whitespace) {
        eprintln!("server-db: bind-host needs a login and a mail server host");
        return 2;
    }
    if config.is_configured_server(&srv.host, port, tls) {
        eprintln!("server-db: {srv} is the configured mail server; its logins need no binding");
        return 1;
    }
    let dir = std::path::Path::new(&config.data_dir);
    let mut found: Vec<String> = Vec::new();
    for h in [
        crate::auth::user_data::hash_email(login),
        crate::auth::user_data::hash_email(&login.to_lowercase()),
        legacy_custom_host_hash(login, &srv.host),
    ] {
        if dir.join(&h).is_dir() && !found.contains(&h) {
            found.push(h);
        }
    }
    let hash = match found.as_slice() {
        [one] => one.clone(),
        [] => {
            eprintln!("server-db: no data directory is named by {login}");
            return 1;
        }
        _ => {
            eprintln!("server-db: several data directories could be {login}'s: {}", found.join(", "));
            return 1;
        }
    };
    let db = match ServerDb::open(&config.data_dir) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("server-db: {e}");
            return 3;
        }
    };
    // What binding would take away: the directory's two-step verification
    // (that server checks only its own password), and the configured
    // server's sign-in, which would no longer find it.
    let factor = match has_any_factor(&config.data_dir, &hash) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("server-db: could not read {hash}: {e}");
            return 3;
        }
    };
    let h = hash.clone();
    let configured_logins = match server::with_server_db(&db, move |c| server::logins_for_hash(c, &h)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("server-db: {e}");
            return 3;
        }
    };
    println!("server-db: {hash} will be the data directory of {login} on {srv}.");
    if factor {
        println!("  It has two-step verification; signing in on {srv} asks only that server's password, not the second step.");
    }
    if !configured_logins.is_empty() {
        println!(
            "  The configured mail server's sign-in uses it now (as {}); there it would get a new, empty directory.",
            configured_logins.join(", ")
        );
    }
    if (factor || !configured_logins.is_empty()) && !force {
        eprintln!("server-db: not bound; run again with --force if that is what you want");
        return 1;
    }
    let now = chrono::Utc::now().timestamp();
    let (l, h, s) = (login.to_lowercase(), hash.clone(), srv.clone());
    let detail = srv.to_string();
    let result = server::with_server_db(&db, move |c| {
        server::bind_custom_host(c, &h, &l, &s.host, s.port, s.tls, now)?;
        server::log_admin_action(c, now, "(command line)", "bind_host", Some(&l), Some(&detail))
    })
    .await;
    match result {
        Ok(_) => {
            println!("server-db: {hash} bound to {login} on {srv}");
            0
        }
        Err(e) => {
            eprintln!("server-db: {e}");
            3
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_host_keeps_an_older_custom_server_directory_with_its_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().to_str().unwrap();
        let config: crate::config::AppConfig = figment::Figment::new()
            .merge(("data_dir", data))
            .merge(("imap_host", "imap.example.com"))
            .merge(("allow_custom_mail_servers", true))
            .extract()
            .unwrap();
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(server_db_cli(&config, &args(&["bind-host", "Erik@example.org", "imap.example.org"])).await, 1, "no directory");
        let hash = crate::auth::user_data::hash_email("Erik@example.org");
        crate::auth::user_data::provision_user_data(data, &hash).unwrap();
        assert_eq!(server_db_cli(&config, &args(&["bind-host", "Erik@example.org", "IMAP.example.com"])).await, 1, "IMAP_HOST");
        assert_eq!(server_db_cli(&config, &args(&["bind-host", "Erik@example.org"])).await, 2);
        assert_eq!(server_db_cli(&config, &args(&["bind-host", "Erik@example.org", "IMAP.example.org"])).await, 0);
        let db = ServerDb::open(data).unwrap();
        let resolve = |port: u16, tls: bool| {
            let (config, db) = (&config, &db);
            async move {
                let srv = crate::users::login_case::CustomServer::new("imap.example.org", port, tls);
                crate::users::login_case::resolve(config, db, "erik@example.org", crate::users::login_case::Scope::Custom(srv))
                    .await
                    .unwrap()
                    .hash
            }
        };
        assert_eq!(resolve(993, true).await, hash);
        assert_ne!(resolve(143, false).await, hash, "bound to port 993 with TLS only");
        let log = server::with_server_db(&db, |c| server::list_admin_log(c, 10)).await.unwrap();
        assert_eq!(log[0].action, "bind_host");
    }

    /// `bind-host` would hand a directory with two-step verification, or one
    /// the configured server's sign-in uses, to another server whose own
    /// password alone opens it. Before: done without a word. Now: refused
    /// without --force, saying what would happen.
    #[tokio::test]
    async fn bind_host_wants_force_for_a_directory_with_two_step_or_in_use() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().to_str().unwrap();
        let config: crate::config::AppConfig = figment::Figment::new()
            .merge(("data_dir", data))
            .merge(("imap_host", "imap.example.com"))
            .merge(("allow_custom_mail_servers", true))
            .extract()
            .unwrap();
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let hash = crate::auth::user_data::hash_email("erik@example.com");
        crate::auth::user_data::provision_user_data(data, &hash).unwrap();
        let conn = rusqlite::Connection::open(std::path::Path::new(data).join(&hash).join("db.sqlite")).unwrap();
        crate::db::mfa::upsert_totp_secret(&conn, &[1u8; 16], &[2u8; 12]).unwrap();
        let bind = |extra: &[&str]| {
            let mut a = vec!["bind-host", "erik@example.com", "imap.example.org"];
            a.extend_from_slice(extra);
            args(&a)
        };
        assert_eq!(server_db_cli(&config, &bind(&[])).await, 1, "two-step verification");
        crate::db::mfa::delete_totp(&conn).unwrap();
        let db = ServerDb::open(data).unwrap();
        crate::users::record_login(&db, "erik@example.com", &hash).await;
        assert_eq!(server_db_cli(&config, &bind(&["--port", "143", "--plain"])).await, 1, "the configured server's");
        let bound = server::with_server_db(&db, server::custom_host_hashes).await.unwrap();
        assert!(bound.is_empty(), "nothing bound");
        assert_eq!(server_db_cli(&config, &bind(&["--port", "143", "--plain", "--force"])).await, 0);
        assert_eq!(server_db_cli(&config, &bind(&["--port"])).await, 2);
    }

    async fn forget_in(mode: &str) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().to_str().unwrap();
        let config: crate::config::AppConfig =
            figment::Figment::new().merge(("data_dir", data)).merge(("login_case", mode)).extract().unwrap();
        let db = ServerDb::open(data).unwrap();
        for (login, hash) in [("Anna@example.com", "aa"), ("anna@example.com", "bb"), ("bob@example.com", "cc")] {
            server::with_server_db(&db, move |c| server::record_login(c, login, hash, 1)).await.unwrap();
        }
        drop(db);
        assert_eq!(server_db_cli(&config, &["forget".into(), "ANNA@example.com".into()]).await, 0);
        let db = ServerDb::open(data).unwrap();
        let log = server::with_server_db(&db, |c| server::list_admin_log(c, 10)).await.unwrap();
        assert_eq!(log[0].target.as_deref(), Some("anna@example.com"));
        server::with_server_db(&db, server::list_users).await.unwrap().into_iter().map(|u| u.login).collect()
    }

    #[tokio::test]
    async fn server_db_forget_takes_every_spelling_in_both_modes() {
        assert_eq!(forget_in("lower").await, ["bob@example.com"]);
        assert_eq!(forget_in("exact").await, ["bob@example.com"], "unchanged");
        let config = crate::config::AppConfig::test_defaults();
        assert_eq!(server_db_cli(&config, &["forget".into()]).await, 2);
    }

    #[tokio::test]
    async fn server_db_pending_restore_and_purged() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().to_str().unwrap();
        let config: crate::config::AppConfig =
            figment::Figment::new().merge(("data_dir", data)).merge(("user_delete_grace_days", 0)).extract().unwrap();
        let db = ServerDb::open(data).unwrap();
        server::with_server_db(&db, |c| server::mark_deletion(c, "carol@example.com", "cc", 1)).await.unwrap();
        server::with_server_db(&db, |c| server::mark_deletion(c, "dave@example.com", "dd", 2)).await.unwrap();
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(server_db_cli(&config, &args(&["pending", "--due"])).await, 0);
        assert_eq!(server_db_cli(&config, &args(&["pending", "--soon"])).await, 2);
        assert_eq!(server_db_cli(&config, &args(&["restore", "Carol@example.com"])).await, 0);
        assert_eq!(server_db_cli(&config, &args(&["restore", "carol@example.com"])).await, 1, "nothing to restore");
        assert_eq!(server_db_cli(&config, &args(&["purged", "dave@example.com"])).await, 0);
        let pending = server::with_server_db(&db, |c| server::pending_deletions(c, None)).await.unwrap();
        assert!(pending.is_empty());
        let log = server::with_server_db(&db, |c| server::list_admin_log(c, 10)).await.unwrap();
        let actions: Vec<(&str, &str)> = log.iter().map(|e| (e.action.as_str(), e.admin.as_str())).collect();
        assert_eq!(actions, [("purge_user", "(command line)"), ("restore_user", "(command line)")]);
    }
}
