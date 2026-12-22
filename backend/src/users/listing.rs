//! With a user directory (USER_DIRECTORY_COMMAND), only the logins it lists
//! may sign in: the mail server may accept other spellings or aliases of a
//! user (`erik` for `erik@example.com` with Dovecot's `auth_default_realm`,
//! another case), and each would be another person to Rave. A listed login
//! is used in the spelling the directory lists it in.
//!
//! The list comes from the helper's `list`, kept for [`FRESH`]; a login not
//! in it asks the helper again (at most every [`RETRY`]), so a user just
//! added can sign in at once. One helper runs at a time: requests that find
//! the list too old wait for the one running and use its list (many
//! sign-ins with unknown logins do not start many helpers).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::config::AppConfig;

/// How long a list is used for logins found in it.
const FRESH: Duration = Duration::from_secs(30);
/// How soon a login not in the list may ask the helper again.
const RETRY: Duration = Duration::from_secs(2);

/// One login as the directory lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListedAccount {
    login: String,
    disabled: bool,
}

/// The listed logins by their lower-case form, as listed.
type Listed = Arc<HashMap<String, ListedAccount>>;
type Cache = HashMap<String, (Instant, Listed)>;

/// Per helper command (tests run several side by side).
static LISTS: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
/// Held while a helper lists the users.
static LISTING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

enum Cached {
    Found(ListedAccount),
    NotListed,
    Stale,
}

fn cached(command: &str, wanted: &str) -> Cached {
    let lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some((at, users)) = lists.get(command) else { return Cached::Stale };
    match users.get(wanted) {
        Some(listed) if at.elapsed() < FRESH => Cached::Found(listed.clone()),
        _ if at.elapsed() < RETRY => Cached::NotListed,
        _ => Cached::Stale,
    }
}

async fn lookup(config: &AppConfig, login: &str) -> Result<Option<ListedAccount>, String> {
    let Some(command) = config.user_directory_command.clone() else {
        return Ok(Some(ListedAccount { login: login.to_string(), disabled: false }));
    };
    let wanted = login.trim().to_lowercase();
    match cached(&command, &wanted) {
        Cached::Found(a) => return Ok(Some(a)),
        Cached::NotListed => return Ok(None),
        Cached::Stale => {}
    }
    let _running = LISTING.lock().await;
    // Listed while this one waited?
    match cached(&command, &wanted) {
        Cached::Found(a) => return Ok(Some(a)),
        Cached::NotListed => return Ok(None),
        Cached::Stale => {}
    }
    let out = crate::routes::admin::directory(config, serde_json::json!({ "op": "list" }))
        .await
        .map_err(|e| format!("The user directory could not be listed: {e:?}"))?;
    let value: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| format!("The user directory's list is unreadable: {e}"))?;
    let users: HashMap<String, ListedAccount> = value["users"]
        .as_array()
        .ok_or("The user directory's list has no users")?
        .iter()
        .filter_map(|u| {
            let login = u["username"].as_str()?.trim().to_string();
            let disabled = u["disabled"].as_bool().unwrap_or(false);
            Some((login.to_lowercase(), ListedAccount { login, disabled }))
        })
        .collect();
    let found = users.get(&wanted).cloned();
    LISTS.lock().unwrap_or_else(|e| e.into_inner()).insert(command, (Instant::now(), Arc::new(users)));
    Ok(found)
}

/// The login as the directory lists it, `None` when it is not listed, or
/// `login` unchanged without a directory. `Err`: the helper failed (sign-in
/// is refused, not let through).
pub async fn listed_login(config: &AppConfig, login: &str) -> Result<Option<String>, String> {
    Ok(lookup(config, login).await?.map(|a| a.login))
}

/// As [`listed_login`], but also `None` for an account the directory marks
/// disabled. Used where no IMAP password check follows (SSO sign-in and the
/// mailbox-token introspection).
pub async fn listed_active_login(config: &AppConfig, login: &str) -> Result<Option<String>, String> {
    Ok(lookup(config, login).await?.filter(|a| !a.disabled).map(|a| a.login))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A helper that lists `Erik@Example.com` and counts its runs in `runs`.
    fn helper(dir: &std::path::Path) -> (String, std::path::PathBuf) {
        let runs = dir.join("runs");
        let script = dir.join("dir.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncat >/dev/null\necho x >>'{}'\nsleep 0.2\necho '{{\"users\":[{{\"username\":\"Erik@Example.com\"}}]}}'\n",
                runs.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        (script.to_string_lossy().into_owned(), runs)
    }

    /// The login goes on as listed (the directory's spelling, not lower
    /// case), and unknown logins asked side by side run the helper once.
    #[tokio::test]
    async fn listed_spelling_and_one_helper_for_many_unknown_logins() {
        let tmp = tempfile::tempdir().unwrap();
        let (command, runs) = helper(tmp.path());
        let config: AppConfig = figment::Figment::new().merge(("user_directory_command", command)).extract().unwrap();
        assert_eq!(listed_login(&config, " erik@example.COM ").await.unwrap().as_deref(), Some("Erik@Example.com"));
        LISTS.lock().unwrap().clear();
        std::fs::remove_file(&runs).unwrap();
        let asks = (0..20).map(|n| {
            let config = config.clone();
            async move { listed_login(&config, &format!("nobody{n}@example.com")).await }
        });
        for r in futures::future::join_all(asks).await {
            assert_eq!(r.unwrap(), None);
        }
        let n = std::fs::read_to_string(&runs).unwrap().lines().count();
        assert_eq!(n, 1, "one helper for all of them");
    }
}
