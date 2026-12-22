use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

use super::connection::{connect, ConnectTarget, ImapStream};
use super::error::ImapError;
use super::types::ImapCredentials;

/// An authenticated IMAP session over our stream wrapper, with the
/// account's [`SessionCache::forget`] count when it was handed out: one
/// handed out before the account was forgotten is not kept after use.
pub(crate) struct ImapSession {
    inner: async_imap::Session<ImapStream>,
    epoch: u64,
}

impl std::ops::Deref for ImapSession {
    type Target = async_imap::Session<ImapStream>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for ImapSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

/// Max number of brand-new IMAP connections (TCP+TLS+LOGIN) allowed to be
/// opened concurrently for a single account. Only one cached slot exists per
/// account, so any request that doesn't win it falls through to `connect()`;
/// without a cap, a burst of concurrent requests (e.g. an unbatched bulk
/// action over hundreds of messages) opens one connection per request all at
/// once, which is what actually OOM-killed the process.
const MAX_CONCURRENT_CONNECTS_PER_ACCOUNT: usize = 4;

/// A kept session unused for longer is not handed out (it is closed and a
/// new one opened): servers log idle sessions out (Dovecot after 30 minutes)
/// and NAT routers forget quiet connections, and the first command on such a
/// session fails, which the caller would see as an error.
const MAX_IDLE: Duration = Duration::from_secs(5 * 60);

/// One reusable session per account (email@host).
///
/// Acquiring takes the session out of the slot; releasing puts it back.
/// On error paths, callers simply drop the session rather than calling
/// `release`, ensuring a broken connection is never reused.
pub struct SessionCache {
    slots: Mutex<HashMap<String, (ImapSession, Instant)>>,
    connect_limits: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// How often each account (lowercase email) was forgotten.
    epochs: Mutex<HashMap<String, u64>>,
}

impl SessionCache {
    pub fn new() -> Self {
        SessionCache {
            slots: Mutex::new(HashMap::new()),
            connect_limits: Mutex::new(HashMap::new()),
            epochs: Mutex::new(HashMap::new()),
        }
    }

    fn epoch(&self, email: &str) -> u64 {
        self.epochs.lock().unwrap().get(&email.to_lowercase()).copied().unwrap_or(0)
    }

    fn key(creds: &ImapCredentials) -> String {
        format!("{}@{}", creds.email, creds.host)
    }

    fn connect_limit(&self, key: &str) -> Arc<Semaphore> {
        let mut limits = self.connect_limits.lock().unwrap();
        limits
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTS_PER_ACCOUNT)))
            .clone()
    }

    /// Take an existing session from the cache, or create a new one.
    ///
    /// The lock is released before the async connect so we never hold a
    /// `std::sync::MutexGuard` across an `.await`.
    pub(crate) async fn acquire(
        &self,
        creds: &ImapCredentials,
        target: &ConnectTarget,
        tls_connector: &async_native_tls::TlsConnector,
    ) -> Result<ImapSession, ImapError> {
        let key = Self::key(creds);
        let epoch = self.epoch(&creds.email);
        {
            let mut slots = self.slots.lock().unwrap();
            if let Some((session, released)) = slots.remove(&key)
                && released.elapsed() < MAX_IDLE
            {
                return Ok(session);
            }
        }
        // Bound how many callers can open a fresh connection for this
        // account at once; excess callers queue here instead of all
        // connecting simultaneously.
        let limiter = self.connect_limit(&key);
        let _permit = limiter
            .acquire_owned()
            .await
            .expect("connect semaphore is never closed");
        let inner = connect(creds, target, tls_connector).await?;
        Ok(ImapSession { inner, epoch })
    }

    /// Drop the sessions kept for `email` on any host (closing them); those
    /// in use now are closed when they are done, not kept.
    pub fn forget(&self, email: &str) {
        *self.epochs.lock().unwrap().entry(email.to_lowercase()).or_default() += 1;
        self.slots.lock().unwrap().retain(|k, _| !is_of(k, email));
        self.connect_limits.lock().unwrap().retain(|k, _| !is_of(k, email));
    }

    /// Return a healthy session to the cache after a successful operation.
    pub(crate) fn release(&self, creds: &ImapCredentials, session: ImapSession) {
        if session.epoch != self.epoch(&creds.email) {
            // Handed out before the account was forgotten (its rights changed).
            return;
        }
        let key = Self::key(creds);
        let mut slots = self.slots.lock().unwrap();
        slots.insert(key, (session, Instant::now()));
    }
}

/// Whether a cache key (`<email>@<host>`) is `email`'s, in any case: the
/// sign-in name keeps the case it was typed in, while the logins that
/// forget an account (shared mailbox members) are lower case.
fn is_of(key: &str, email: &str) -> bool {
    key.len() > email.len()
        && key.as_bytes()[email.len()] == b'@'
        && key.get(..email.len()).is_some_and(|k| k.eq_ignore_ascii_case(email))
}

#[cfg(test)]
mod tests {
    use super::is_of;

    #[test]
    fn keys_of_an_account_in_any_case() {
        assert!(is_of("alice@example.com@imap.example.com", "alice@example.com"));
        assert!(is_of("Alice@Example.com@imap.example.com", "alice@example.com"));
        assert!(is_of("alice@example.com@imap.example.com", "ALICE@example.com"));
        assert!(!is_of("alice@example.com.evil@imap.example.com", "alice@example.com"));
        assert!(!is_of("malice@example.com@imap.example.com", "alice@example.com"));
        assert!(!is_of("alice@example.com", "alice@example.com"));
        assert!(!is_of("ålice@example.com@h", "alice@example.com"));
    }
}
