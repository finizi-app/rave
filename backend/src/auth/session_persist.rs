//! Optional on-disk persistence for sessions, so users stay signed in across a
//! server restart or redeploy (SESSION_PERSIST=true).
//!
//! A session holds the mailbox password (it is needed for every IMAP command), so it
//! must never sit on disk readable. Each session is stored as one file:
//!   - named after SHA-256 of the session token, so the token itself is not on disk;
//!   - AES-256-GCM encrypted with a key derived from the token.
//!
//! The token only exists in the user's HttpOnly cookie. A copy of the data directory
//! alone therefore reveals nothing; a session is restored only when its browser
//! presents the cookie again. The file mtime is the last-access time and is checked
//! against the session timeout on restore.

use std::path::{Path, PathBuf};
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
pub struct PersistedSession {
    pub browser_id: String,
    pub account_id: String,
    pub email: String,
    pub password: String,
    pub user_hash: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_tls: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: bool,
    /// How it was signed in; sessions saved before this was recorded read
    /// as the password alone.
    #[serde(default)]
    pub auth_method: crate::auth::session::AuthMethod,
    /// The b4b-api session this was bound to. `None` in every file: a
    /// session bound to one (SSO) is never saved (see
    /// [`SessionStore::persist_save`]). The field keeps what a saved session
    /// is explicit, and a restore carries it into the session again.
    #[serde(default)]
    pub sid: Option<String>,
    /// Local second-factor step-up of an OIDC session, kept apart from
    /// `auth_method` so the SSO session marker and checks remain active.
    #[serde(default)]
    pub local_step_up: Option<crate::auth::session::AuthMethod>,
    /// When the session was created (Unix milliseconds), inside the sealed
    /// copy so it survives restarts and file copies.
    #[serde(default)]
    pub created_at: i64,
}

/// Files start with this marker since sessions can be bound to a b4b-api
/// session. A file without it was written earlier, by code that could not
/// tell an SSO session from a password one: on upgrade every one of them is
/// deleted (an SSO session must not come back after a restart, and its b4b
/// session could not revoke it anymore).
const MAGIC: [u8; 8] = *b"ravsess2";

#[derive(Debug, Clone)]
pub struct SessionPersist {
    dir: PathBuf,
}

impl SessionPersist {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self, String> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(|e| format!("session dir {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self { dir })
    }

    fn path(&self, token: &str) -> PathBuf {
        self.dir.join(Self::file_name(token))
    }

    /// Name of the file a session is kept in: a hash of its token, which
    /// cannot be turned back into the token.
    pub fn file_name(token: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"rav-session-file\n");
        h.update(token.as_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The file `name` (from [`Self::file_name`]), if the name is one.
    fn named(&self, name: &str) -> Option<PathBuf> {
        (name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())).then(|| self.dir.join(name))
    }

    /// When the session in file `name` was last active, if it still exists
    /// and was not idle longer than `timeout` (it could be restored).
    pub fn last_active(&self, name: &str, timeout: Duration) -> Option<std::time::SystemTime> {
        let modified = std::fs::metadata(self.named(name)?).ok()?.modified().ok()?;
        (modified.elapsed().unwrap_or_default() <= timeout).then_some(modified)
    }

    /// Delete the session in file `name`: its browser can no longer restore it.
    pub fn delete_named(&self, name: &str) {
        if let Some(path) = self.named(name) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn cipher(token: &str) -> Aes256Gcm {
        use hmac::{KeyInit as _, Mac, SimpleHmac};
        let mut mac = SimpleHmac::<Sha256>::new_from_slice(token.as_bytes()).expect("HMAC accepts any key length");
        mac.update(b"session-store");
        let key_bytes = mac.finalize().into_bytes();
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes))
    }

    pub fn save(&self, token: &str, session: &PersistedSession) {
        let Ok(plain) = serde_json::to_vec(session) else { return };
        let mut nonce = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce);
        let Ok(sealed) = Self::cipher(token).encrypt(Nonce::from_slice(&nonce), plain.as_slice()) else { return };
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);

        let path = self.path(token);
        let tmp = path.with_extension("tmp");
        if write_private(&tmp, &out).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// Decrypt the session for `token`, unless it was idle longer than `timeout`
    /// (then the file is removed).
    pub fn load(&self, token: &str, timeout: Duration) -> Option<PersistedSession> {
        let path = self.path(token);
        let idle = std::fs::metadata(&path).ok()?.modified().ok()?.elapsed().unwrap_or_default();
        if idle > timeout {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        let data = std::fs::read(&path).ok()?;
        if !data.starts_with(&MAGIC) {
            // Written before the format marker: not restorable (see `MAGIC`).
            let _ = std::fs::remove_file(&path);
            return None;
        }
        let data = &data[MAGIC.len()..];
        if data.len() < 12 {
            return None;
        }
        let (nonce, sealed) = data.split_at(12);
        let plain = Self::cipher(token).decrypt(Nonce::from_slice(nonce), sealed).ok()?;
        serde_json::from_slice(&plain).ok()
    }

    /// Record activity (the file mtime is the last-access time).
    pub fn touch(&self, token: &str) {
        if let Ok(f) = std::fs::OpenOptions::new().append(true).open(self.path(token)) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    }

    pub fn delete(&self, token: &str) {
        let _ = std::fs::remove_file(self.path(token));
    }

    /// Remove files of sessions idle longer than `timeout` (never restored),
    /// and every file from before the format marker (see [`MAGIC`]).
    pub fn prune(&self, timeout: Duration) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        for e in entries.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|idle| idle > timeout);
            if old || !starts_with_marker(&e.path()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(data)
}

/// Whether the session file at `path` is in the current format (it starts
/// with [`MAGIC`]). Files without it predate the marker and are removed.
fn starts_with_marker(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 8];
    file.read_exact(&mut head).is_ok_and(|_| head == MAGIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> PersistedSession {
        PersistedSession {
            browser_id: "b".into(),
            account_id: "a".into(),
            email: "u@example.com".into(),
            password: "secret".into(),
            user_hash: "h".into(),
            imap_host: "imap".into(),
            imap_port: 993,
            imap_tls: true,
            smtp_host: "smtp".into(),
            smtp_port: 587,
            smtp_tls: true,
            auth_method: Default::default(),
            sid: None,
            local_step_up: None,
            created_at: 100,
        }
    }

    #[test]
    fn round_trips_only_with_the_token_and_keeps_secrets_off_disk() {
        let dir = tempfile::tempdir().unwrap();
        let p = SessionPersist::new(dir.path()).unwrap();
        p.save("token-1", &sample());

        let loaded = p.load("token-1", Duration::from_secs(60)).unwrap();
        assert_eq!(loaded.password, "secret");
        assert!(p.load("token-2", Duration::from_secs(60)).is_none());

        for e in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            assert!(!name.contains("token-1"));
            let bytes = std::fs::read(e.path()).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("secret"));
            assert!(!String::from_utf8_lossy(&bytes).contains("u@example.com"));
        }

        p.delete("token-1");
        assert!(p.load("token-1", Duration::from_secs(60)).is_none());
    }

    #[test]
    fn a_file_can_be_checked_and_deleted_by_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = SessionPersist::new(dir.path()).unwrap();
        p.save("tok", &sample());
        let name = SessionPersist::file_name("tok");
        assert!(!name.contains("tok"));
        assert!(p.last_active(&name, Duration::from_secs(60)).is_some());
        assert!(p.last_active("../etc/passwd", Duration::from_secs(60)).is_none());
        p.delete_named("not-a-hash");
        p.delete_named(&name);
        assert!(p.load("tok", Duration::from_secs(60)).is_none());
        assert!(p.last_active(&name, Duration::from_secs(60)).is_none());
    }

    #[test]
    fn expired_sessions_are_not_restored() {
        let dir = tempfile::tempdir().unwrap();
        let p = SessionPersist::new(dir.path()).unwrap();
        p.save("t", &sample());
        std::thread::sleep(Duration::from_millis(20));
        assert!(p.load("t", Duration::from_millis(1)).is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn files_from_before_the_marker_are_deleted_on_load_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let p = SessionPersist::new(dir.path()).unwrap();
        // A file as the code before the marker wrote them: nonce and
        // ciphertext, no marker in front.
        let legacy_load = dir.path().join(SessionPersist::file_name("gone"));
        std::fs::write(&legacy_load, [0u8; 40]).unwrap();
        assert!(p.load("gone", Duration::from_secs(60)).is_none());
        assert!(!legacy_load.exists(), "a file from before the marker is deleted, not restored");

        // Another one that only the startup sweep (prune) reaches, and a
        // current file, which stays.
        let legacy_prune = dir.path().join(SessionPersist::file_name("stale"));
        std::fs::write(&legacy_prune, [0u8; 40]).unwrap();
        p.save("tok", &sample());
        p.prune(Duration::from_secs(3600));
        assert!(!legacy_prune.exists());
        assert!(p.load("tok", Duration::from_secs(3600)).is_some());
    }
}
