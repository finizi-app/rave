//! The built-in user directory helper for a Dovecot passwd-file:
//!
//!     rav-email-server user-directory passwd-file <path>
//!
//! It reads one JSON request on stdin and follows the password change helper
//! contract (`auth/password_change.rs`): exit 0 done, 1 rejected (invalid
//! input), 2 no such user, 3 failure, 4 `add` of an existing login. So the
//! stack can point `PASSWORD_CHANGE_COMMAND` straight at it, the legacy input
//! `{"username", "new_password"}` (no `op`) is `set_password`.
//!
//! Requests: `{"op": "list"}` (prints `{"users": [{"username", "disabled"}]}`),
//! and `add`, `set_password` (with `password`), `disable`, `enable`, `delete`
//! (with `username`).
//!
//! Edits use the same protocol as `deploy/stack/rave-stack`: an exclusive
//! flock on `<path>.lock`, the new list written to `<path>.new` (mode 0600)
//! and renamed over the old one, so both can be used side by side. Lines of
//! other users are kept byte for byte.
//!
//! A disabled user has `nologin` among the line's extra fields: Dovecot's
//! login processes refuse them (IMAP, ManageSieve), while LMTP still delivers
//! fetched mail, and `enable` removes the field again.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use argon2::password_hash::{PasswordHasher, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;
use serde::Deserialize;

/// Longest password accepted, in characters (as for password change).
const MAX_PASSWORD_CHARS: usize = crate::auth::password_change::MAX_PASSWORD_CHARS;

/// The extra field that stops sign-in (see the module comment).
const NOLOGIN: &str = "nologin";

/// What `doveadm pw -s ARGON2ID` makes in Dovecot 2.4: 64 MiB, 3 passes,
/// one lane, a 16-byte salt and a 32-byte hash.
pub const DOVECOT_ARGON2ID: (u32, u32, u32) = (65536, 3, 1);
const SALT_BYTES: usize = 16;
const HASH_BYTES: usize = 32;

/// Same rule as `check_login` in rave-stack: an address, or a bare name for
/// an existing single-user Maildir. Nothing that could break a passwd-file
/// line (`:`, whitespace, control characters) or be a path.
static LOGIN_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^[a-z0-9][a-z0-9._%+-]*(@[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+)?$")
        .expect("valid regex")
});

/// Why a request did not succeed, as the exit code tells the caller.
#[derive(Debug, PartialEq)]
pub enum DirError {
    /// Invalid input or a refused change (exit 1).
    Rejected(String),
    /// No such user (exit 2).
    NoUser,
    /// `add` of a login that exists (exit 4).
    Exists,
    /// Reading or writing the list failed (exit 3).
    Failed(String),
}

impl DirError {
    pub fn exit_code(&self) -> i32 {
        match self {
            DirError::Rejected(_) => 1,
            DirError::NoUser => 2,
            DirError::Failed(_) => 3,
            DirError::Exists => 4,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    op: Option<String>,
    username: Option<String>,
    // `new_password` is the password change helper's name for it.
    #[serde(alias = "new_password")]
    password: Option<String>,
}

/// One request against one passwd-file.
pub struct PasswdFile {
    path: PathBuf,
    params: Params,
}

impl PasswdFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let (m, t, p) = DOVECOT_ARGON2ID;
        Self::with_params(path, Params::new(m, t, p, Some(HASH_BYTES)).expect("valid argon2 params"))
    }

    /// Cheaper hashing for tests (the format is the same).
    pub fn with_params(path: impl Into<PathBuf>, params: Params) -> Self {
        Self { path: path.into(), params }
    }

    /// Run the JSON request in `input`: what it produced (a change, or the
    /// list to print), or why it failed.
    pub fn handle(&self, input: &[u8]) -> Result<Outcome, DirError> {
        let req: Request =
            serde_json::from_slice(input).map_err(|e| DirError::Rejected(format!("invalid request: {e}")))?;
        let op = req.op.as_deref().unwrap_or("set_password");
        if op == "list" {
            return Ok(Outcome::Listed(self.list()?));
        }
        let raw = req.username.as_deref().ok_or_else(|| DirError::Rejected("username is missing".into()))?;
        let login = check_login(raw, op == "add")?;
        let password = || -> Result<&str, DirError> {
            let p = req.password.as_deref().ok_or_else(|| DirError::Rejected("password is missing".into()))?;
            check_password(p)?;
            Ok(p)
        };
        let result = match op {
            "add" => {
                let hash = self.hash(password()?)?;
                self.edit(|lines| {
                    if lines.iter().any(|l| line_login(l) == Some(login.as_str())) {
                        return Err(DirError::Exists);
                    }
                    if lines.last().is_some_and(|l| !l.ends_with('\n')) {
                        lines.last_mut().unwrap().push('\n');
                    }
                    lines.push(format!("{login}:{hash}::::::\n"));
                    Ok(())
                })
            }
            "set_password" => {
                let hash = self.hash(password()?)?;
                self.edit_user(&login, |fields| {
                    pad(fields, 2);
                    fields[1] = hash.clone();
                })
            }
            "disable" => self.edit_user(&login, |fields| {
                pad(fields, 8);
                if !is_disabled(&fields[7]) {
                    fields[7] = if fields[7].is_empty() { NOLOGIN.into() } else { format!("{} {NOLOGIN}", fields[7]) };
                }
            }),
            "enable" => self.edit_user(&login, |fields| {
                if fields.len() >= 8 && is_disabled(&fields[7]) {
                    fields[7] = fields[7].split(' ').filter(|t| !is_nologin(t)).collect::<Vec<_>>().join(" ");
                }
            }),
            "delete" => self.edit(|lines| {
                let before = lines.len();
                lines.retain(|l| line_login(l) != Some(login.as_str()));
                if lines.len() == before { Err(DirError::NoUser) } else { Ok(()) }
            }),
            other => Err(DirError::Rejected(format!("unknown op '{other}'"))),
        };
        result.map(|()| Outcome::Changed)
    }

    fn list(&self) -> Result<serde_json::Value, DirError> {
        let users: Vec<_> = read_lines(&self.path)?
            .iter()
            .filter_map(|l| {
                let login = line_login(l)?;
                let fields = split_fields(l);
                Some(serde_json::json!({
                    "username": login,
                    "disabled": fields.get(7).is_some_and(|f| is_disabled(f)),
                }))
            })
            .collect();
        Ok(serde_json::json!({ "users": users }))
    }

    fn hash(&self, password: &str) -> Result<String, DirError> {
        let mut salt = [0u8; SALT_BYTES];
        rand::rng().fill_bytes(&mut salt);
        let salt = SaltString::encode_b64(&salt).map_err(|e| DirError::Failed(format!("salt: {e}")))?;
        let hash = Argon2::new(Algorithm::Argon2id, Version::V0x13, self.params.clone())
            .hash_password(password.as_bytes(), &salt)
            .map_err(|e| DirError::Failed(format!("hashing failed: {e}")))?;
        Ok(format!("{{ARGON2ID}}{hash}"))
    }

    /// Change the fields of every line of `login` (normally one).
    fn edit_user(&self, login: &str, change: impl Fn(&mut Vec<String>)) -> Result<(), DirError> {
        self.edit(|lines| {
            let mut found = false;
            for line in lines.iter_mut().filter(|l| line_login(l) == Some(login)) {
                found = true;
                let (body, end) = split_ending(line);
                let mut fields = split_fields(body);
                change(&mut fields);
                *line = format!("{}{end}", fields.join(":"));
            }
            if found { Ok(()) } else { Err(DirError::NoUser) }
        })
    }

    /// Rewrite the list under the lock, as rave-stack's `edit_passwd` does.
    fn edit(&self, change: impl FnOnce(&mut Vec<String>) -> Result<(), DirError>) -> Result<(), DirError> {
        let _lock = lock(&sibling(&self.path, "lock"))?;
        let mut lines = read_lines(&self.path)?;
        change(&mut lines)?;
        let new = sibling(&self.path, "new");
        let failed = |what: &str, e: std::io::Error| DirError::Failed(format!("{what} {}: {e}", new.display()));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&new)
            .map_err(|e| failed("cannot write", e))?;
        // A leftover `.new` from an interrupted edit keeps its old mode.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(|e| failed("cannot chmod", e))?;
        file.write_all(lines.concat().as_bytes()).map_err(|e| failed("cannot write", e))?;
        file.sync_all().map_err(|e| failed("cannot sync", e))?;
        std::fs::rename(&new, &self.path).map_err(|e| failed("cannot rename", e))?;
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = File::open(dir).and_then(|d| d.sync_all());
        }
        Ok(())
    }
}

/// What a successful request produced.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Changed,
    Listed(serde_json::Value),
}

/// `user-directory passwd-file <path>` from main: run one request from stdin
/// and return the exit code. Passwords never reach stdout or stderr.
pub fn run_cli(args: &[String]) -> i32 {
    let (Some("passwd-file"), Some(path), None) = (args.first().map(String::as_str), args.get(1), args.get(2)) else {
        eprintln!("usage: rav-email-server user-directory passwd-file <path>  (JSON request on stdin)");
        return 3;
    };
    let mut input = Vec::new();
    if let Err(e) = std::io::Read::read_to_end(&mut std::io::stdin(), &mut input) {
        eprintln!("user-directory: cannot read stdin: {e}");
        return 3;
    }
    match PasswdFile::new(path).handle(&input) {
        Ok(Outcome::Listed(v)) => {
            println!("{v}");
            0
        }
        Ok(Outcome::Changed) => {
            revoke_invitations_for_directory_change(&input);
            // Dovecot checks the file again at most once a second; wait so
            // the change is in effect when we report success.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            0
        }
        Err(e) => {
            match &e {
                DirError::Rejected(m) | DirError::Failed(m) => eprintln!("user-directory: {m}"),
                DirError::NoUser => eprintln!("user-directory: no such user"),
                DirError::Exists => eprintln!("user-directory: the login exists already"),
            }
            e.exit_code()
        }
    }
}

/// A CLI `disable` or `delete` of a user revokes their pending SSO
/// invitations in `DATA_DIR/server.sqlite` when that database is there (the
/// web routes do the same). The other operations leave invitations alone.
fn revoke_invitations_for_directory_change(input: &[u8]) {
    let Ok(request) = serde_json::from_slice::<serde_json::Value>(input) else { return };
    let op = request.get("op").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(op, "disable" | "delete") {
        return;
    }
    let Some(login) = request.get("username").and_then(|v| v.as_str()) else { return };
    let Some(data_dir) = std::env::var_os("DATA_DIR") else { return };
    let path = Path::new(&data_dir).join("server.sqlite");
    if !path.is_file() {
        return;
    }
    if let Err(e) = revoke_invitations_in(&path, login, chrono::Utc::now().timestamp()) {
        eprintln!("user-directory: {e}");
    }
}

/// Revoke `login`'s pending SSO invitations in the server database at `path`
/// (which must exist). The connection gets the server database's SQL
/// functions, as the pool's do: its queries need `rave_lower`.
fn revoke_invitations_in(path: &Path, login: &str, now: i64) -> Result<usize, String> {
    let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("could not open the server database: {e}"))?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
    crate::db::server::register_functions(&conn).map_err(|e| format!("could not open the server database: {e}"))?;
    crate::db::server::revoke_sso_invitations_for_login(&conn, login, now)
        .map_err(|e| format!("could not revoke pending SSO invitations: {e}"))
}

/// Validate a login. Dovecot compares logins in lower case
/// (`auth_username_format`), so a lookup is lowered too; a new login must
/// already be lower case so the list stays clean.
fn check_login(raw: &str, strict: bool) -> Result<String, DirError> {
    let login = if strict { raw.to_string() } else { raw.to_ascii_lowercase() };
    if login != login.to_ascii_lowercase() {
        return Err(DirError::Rejected(format!("logins are lower case: use {}", login.to_ascii_lowercase())));
    }
    if login.len() > 254 || !LOGIN_RE.is_match(&login) {
        return Err(DirError::Rejected("not a valid login (an e-mail address such as anna@example.com)".into()));
    }
    Ok(login)
}

fn check_password(p: &str) -> Result<(), DirError> {
    if p.is_empty() {
        return Err(DirError::Rejected("the password is empty".into()));
    }
    if p.chars().count() > MAX_PASSWORD_CHARS {
        return Err(DirError::Rejected(format!("the password is longer than {MAX_PASSWORD_CHARS} characters")));
    }
    if p.chars().any(char::is_control) {
        return Err(DirError::Rejected("the password contains control characters".into()));
    }
    Ok(())
}

fn sibling(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

/// Hold an exclusive flock on `path` (created 0600) until the file is dropped.
fn lock(path: &Path) -> Result<File, DirError> {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| DirError::Failed(format!("cannot open {}: {e}", path.display())))?;
    // SAFETY: flock on a descriptor we own; it is released when `file` closes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(DirError::Failed(format!("cannot lock {}: {}", path.display(), std::io::Error::last_os_error())));
    }
    Ok(file)
}

/// The file as lines, each with its line ending. A missing file is empty
/// (Dovecot's start.sh creates it, but `add` may come first).
fn read_lines(path: &Path) -> Result<Vec<String>, DirError> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| DirError::Failed(format!("{} is not UTF-8", path.display())))?;
            Ok(text.split_inclusive('\n').map(str::to_string).collect())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(DirError::Failed(format!("cannot read {}: {e}", path.display()))),
    }
}

fn split_ending(line: &str) -> (&str, &str) {
    let body = line.trim_end_matches(['\n', '\r']);
    (body, &line[body.len()..])
}

/// The login of a user line; None for comments and blank lines.
fn line_login(line: &str) -> Option<&str> {
    let (body, _) = split_ending(line);
    if body.is_empty() || body.starts_with('#') {
        return None;
    }
    Some(body.split(':').next().unwrap_or(body))
}

/// user:password:uid:gid:gecos:home:shell:extra fields (which may hold ':').
fn split_fields(body: &str) -> Vec<String> {
    let (body, _) = split_ending(body);
    body.splitn(8, ':').map(str::to_string).collect()
}

fn pad(fields: &mut Vec<String>, n: usize) {
    while fields.len() < n {
        fields.push(String::new());
    }
}

fn is_nologin(token: &str) -> bool {
    token == NOLOGIN || token.starts_with("nologin=")
}

fn is_disabled(extra: &str) -> bool {
    extra.split(' ').any(is_nologin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::{PasswordHash, PasswordVerifier};
    use tempfile::TempDir;

    fn dir_file(dir: &TempDir, content: &str) -> (PasswdFile, PathBuf) {
        let path = dir.path().join("passwd");
        std::fs::write(&path, content).unwrap();
        // Minimal cost: the format is what matters here.
        (PasswdFile::with_params(&path, Params::new(8, 1, 1, Some(HASH_BYTES)).unwrap()), path)
    }

    fn req(f: &PasswdFile, json: serde_json::Value) -> Result<Outcome, DirError> {
        f.handle(json.to_string().as_bytes())
    }

    fn verify(hash_field: &str, password: &str) -> bool {
        let phc = hash_field.strip_prefix("{ARGON2ID}").expect("ARGON2ID prefix");
        let parsed = PasswordHash::new(phc).unwrap();
        Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()
    }

    fn line_of(path: &Path, login: &str) -> String {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .find(|l| l.split(':').next() == Some(login))
            .unwrap_or_else(|| panic!("{login} not in file"))
            .to_string()
    }

    const OTHERS: &str = "# users\nbob@example.com:{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHQ$aGFzaA::::::\n\ncarl:{PLAIN}x:1000:1000::/srv/vmail::userdb_quota_rule=*:storage=1G\n";

    #[test]
    fn hash_has_dovecot_format_and_parameters() {
        let dir = TempDir::new().unwrap();
        let f = PasswdFile::new(dir.path().join("passwd"));
        let hash = f.hash("correct horse").unwrap();
        let re = regex::Regex::new(r"^\{ARGON2ID\}\$argon2id\$v=19\$m=65536,t=3,p=1\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$").unwrap();
        assert!(re.is_match(&hash), "{hash}");
        assert!(verify(&hash, "correct horse"));
        assert!(!verify(&hash, "wrong horse"));
        // A fresh salt every time.
        assert_ne!(hash, f.hash("correct horse").unwrap());
    }

    #[test]
    fn verifies_a_hash_made_by_doveadm() {
        // `doveadm pw -s ARGON2ID` in dovecot/dovecot:2.4.5, password "x":
        // the helper's format matches it field for field.
        let dovecot = "{ARGON2ID}$argon2id$v=19$m=65536,t=3,p=1$yRHGEGnJkSuIdh1yWdfomA$TrNvKdVaHqhl58cY8WqWvB4aMNgTgcqh4BXZPBHhAm4";
        assert!(verify(dovecot, "x"));
    }

    #[test]
    fn add_appends_a_line_and_keeps_the_others() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        assert_eq!(req(&f, serde_json::json!({"op": "add", "username": "anna@example.com", "password": "pä:ss wörd"})), Ok(Outcome::Changed));
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with(OTHERS), "other lines kept byte for byte");
        let line = line_of(&path, "anna@example.com");
        let fields: Vec<_> = line.split(':').collect();
        assert_eq!(fields.len(), 8);
        assert!(verify(fields[1], "pä:ss wörd"));
        assert!(fields[2..].iter().all(|f| f.is_empty()));
    }

    #[test]
    fn add_refuses_an_existing_login_and_creates_a_missing_file() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        let r = req(&f, serde_json::json!({"op": "add", "username": "bob@example.com", "password": "secret-1"}));
        assert_eq!(r, Err(DirError::Exists));
        assert_eq!(r.unwrap_err().exit_code(), 4);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHERS);

        std::fs::remove_file(&path).unwrap();
        req(&f, serde_json::json!({"op": "add", "username": "anna@example.com", "password": "secret-1"})).unwrap();
        assert!(line_of(&path, "anna@example.com").starts_with("anna@example.com:{ARGON2ID}"));
    }

    #[test]
    fn add_after_a_last_line_without_newline() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, "bob@example.com:{PLAIN}x::::::");
        req(&f, serde_json::json!({"op": "add", "username": "anna@example.com", "password": "secret-1"})).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with("bob@example.com:{PLAIN}x::::::\nanna@example.com:"), "{content}");
    }

    #[test]
    fn set_password_replaces_only_the_hash() {
        let dir = TempDir::new().unwrap();
        let content = format!("{OTHERS}anna@example.com:{{PLAIN}}old:1000:1000:Anna:/home/anna::nologin userdb_x=1\n");
        let (f, path) = dir_file(&dir, &content);
        req(&f, serde_json::json!({"op": "set_password", "username": "anna@example.com", "password": "new-secret"})).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.starts_with(OTHERS));
        let fields: Vec<String> = line_of(&path, "anna@example.com").split(':').map(String::from).collect();
        assert!(verify(&fields[1], "new-secret"));
        assert_eq!(fields[2..].join(":"), "1000:1000:Anna:/home/anna::nologin userdb_x=1");
    }

    #[test]
    fn legacy_password_change_input_is_set_password() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        let r = f.handle(br#"{"username": "carl", "new_password": "fresh-password"}"#);
        assert_eq!(r, Ok(Outcome::Changed));
        let fields: Vec<String> = line_of(&path, "carl").splitn(3, ':').map(String::from).collect();
        assert!(verify(&fields[1], "fresh-password"));
        assert_eq!(fields[2], "1000:1000::/srv/vmail::userdb_quota_rule=*:storage=1G");
        // Lookups are lower-cased as Dovecot does (a session may carry "Carl").
        f.handle(br#"{"username": "Carl", "new_password": "other-password"}"#).unwrap();
        assert!(verify(line_of(&path, "carl").split(':').nth(1).unwrap(), "other-password"));
    }

    #[test]
    fn unknown_user_is_exit_2_and_changes_nothing() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        for op in ["set_password", "disable", "enable", "delete"] {
            let r = req(&f, serde_json::json!({"op": op, "username": "nobody@example.com", "password": "secret-1"}));
            assert_eq!(r, Err(DirError::NoUser), "{op}");
            assert_eq!(DirError::NoUser.exit_code(), 2);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHERS);
        // "bob" alone is not "bob@example.com", and a comment is not a user.
        assert_eq!(req(&f, serde_json::json!({"op": "delete", "username": "bob"})), Err(DirError::NoUser));
    }

    #[test]
    fn disable_and_enable_round_trip() {
        let dir = TempDir::new().unwrap();
        let content = format!("anna@example.com:{{PLAIN}}x::::::\n{OTHERS}");
        let (f, path) = dir_file(&dir, &content);

        req(&f, serde_json::json!({"op": "disable", "username": "anna@example.com"})).unwrap();
        assert_eq!(line_of(&path, "anna@example.com"), "anna@example.com:{PLAIN}x::::::nologin");
        // Twice is still once.
        req(&f, serde_json::json!({"op": "disable", "username": "anna@example.com"})).unwrap();
        assert_eq!(line_of(&path, "anna@example.com"), "anna@example.com:{PLAIN}x::::::nologin");
        let listed = req(&f, serde_json::json!({"op": "list"})).unwrap();
        assert_eq!(
            listed,
            Outcome::Listed(serde_json::json!({"users": [
                {"username": "anna@example.com", "disabled": true},
                {"username": "bob@example.com", "disabled": false},
                {"username": "carl", "disabled": false},
            ]}))
        );

        req(&f, serde_json::json!({"op": "enable", "username": "anna@example.com"})).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content, "restored byte for byte");
        // Enabling an enabled user changes nothing.
        req(&f, serde_json::json!({"op": "enable", "username": "anna@example.com"})).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }

    #[test]
    fn disable_keeps_other_extra_fields() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        req(&f, serde_json::json!({"op": "disable", "username": "carl"})).unwrap();
        assert_eq!(line_of(&path, "carl"), "carl:{PLAIN}x:1000:1000::/srv/vmail::userdb_quota_rule=*:storage=1G nologin");
        req(&f, serde_json::json!({"op": "enable", "username": "carl"})).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHERS);
        // A short line (no extra fields yet) is padded to the full form.
        let (f, path) = dir_file(&dir, "dora@example.com:{PLAIN}x\n");
        req(&f, serde_json::json!({"op": "disable", "username": "dora@example.com"})).unwrap();
        assert_eq!(line_of(&path, "dora@example.com"), "dora@example.com:{PLAIN}x::::::nologin");
    }

    #[test]
    fn delete_removes_only_that_user() {
        let dir = TempDir::new().unwrap();
        let content = format!("anna@example.com:{{PLAIN}}x::::::\n{OTHERS}");
        let (f, path) = dir_file(&dir, &content);
        req(&f, serde_json::json!({"op": "delete", "username": "anna@example.com"})).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHERS);
    }

    #[test]
    fn written_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        std::fs::write(sibling(&path, "new"), "stale").unwrap();
        std::fs::set_permissions(sibling(&path, "new"), std::fs::Permissions::from_mode(0o644)).unwrap();
        req(&f, serde_json::json!({"op": "disable", "username": "carl"})).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(sibling(&path, "lock")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!sibling(&path, "new").exists());
    }

    #[test]
    fn injection_attempts_are_refused() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, OTHERS);
        let bad_logins = [
            "anna@example.com:{PLAIN}x",
            "anna@example.com\nevil:{PLAIN}x",
            "anna@example.com\r",
            "anna@example.com\0",
            "anna\t@example.com",
            "anna @example.com",
            "../etc/passwd",
            "#comment",
            "",
            "anna@",
            "@example.com",
        ];
        for login in bad_logins {
            for op in ["add", "set_password", "disable", "delete"] {
                let r = req(&f, serde_json::json!({"op": op, "username": login, "password": "secret-1"}));
                assert!(matches!(r, Err(DirError::Rejected(_))), "{op} {login:?}: {r:?}");
            }
        }
        // Upper case is refused for a new login (lookups lower it instead).
        let r = req(&f, serde_json::json!({"op": "add", "username": "Anna@example.com", "password": "secret-1"}));
        assert!(matches!(r, Err(DirError::Rejected(m)) if m.contains("anna@example.com")));
        for password in ["", "a\nb", "a\rb", "a\0b", "tab\there"] {
            let r = req(&f, serde_json::json!({"op": "add", "username": "anna@example.com", "password": password}));
            assert!(matches!(r, Err(DirError::Rejected(_))), "{password:?}");
        }
        let long = "a".repeat(MAX_PASSWORD_CHARS + 1);
        assert!(matches!(req(&f, serde_json::json!({"op": "add", "username": "anna@example.com", "password": long})), Err(DirError::Rejected(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHERS);
    }

    #[test]
    fn malformed_requests_are_rejected() {
        let dir = TempDir::new().unwrap();
        let (f, _) = dir_file(&dir, OTHERS);
        for input in [&b"not json"[..], br#"{"op": "explode", "username": "carl"}"#, br#"{"op": "add", "username": "anna@example.com"}"#, br#"{"op": "disable"}"#, br#"{"username": "carl", "new_password": "x", "extra": 1}"#] {
            let r = f.handle(input);
            assert!(matches!(r, Err(DirError::Rejected(_))), "{}", String::from_utf8_lossy(input));
            assert_eq!(r.unwrap_err().exit_code(), 1);
        }
    }

    #[test]
    fn unreadable_list_is_a_failure() {
        let dir = TempDir::new().unwrap();
        let (f, path) = dir_file(&dir, "");
        std::fs::write(&path, [0xffu8, 0xfe, b'\n']).unwrap();
        let r = req(&f, serde_json::json!({"op": "disable", "username": "carl"}));
        assert!(matches!(r, Err(DirError::Failed(_))));
        assert_eq!(r.unwrap_err().exit_code(), 3);
    }

    #[test]
    fn errors_never_echo_the_password() {
        let dir = TempDir::new().unwrap();
        let (f, _) = dir_file(&dir, OTHERS);
        let secret = "s3cret-value\u{7}";
        let r = req(&f, serde_json::json!({"op": "add", "username": "anna@example.com", "password": secret}));
        let Err(DirError::Rejected(msg)) = r else { panic!("expected Rejected") };
        assert!(!msg.contains("s3cret"));
        // serde's own errors quote input; the password field is a string, so a
        // type error names the type, not the value.
        let Err(DirError::Rejected(msg)) = f.handle(br#"{"username": "carl", "new_password": "s3cret", "nope": "x"}"#) else { panic!() };
        assert!(!msg.contains("s3cret"), "{msg}");
    }

    #[test]
    fn a_held_lock_makes_the_helper_wait() {
        let dir = TempDir::new().unwrap();
        let (_, path) = dir_file(&dir, OTHERS);
        // rave-stack holds the lock (here: this test).
        let held = lock(&sibling(&path, "lock")).unwrap();
        let p = path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let f = PasswdFile::with_params(&p, Params::new(8, 1, 1, Some(HASH_BYTES)).unwrap());
            let r = req(&f, serde_json::json!({"op": "disable", "username": "carl"}));
            tx.send(()).unwrap();
            r
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "edited while the lock was held");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OTHERS);
        drop(held);
        assert_eq!(worker.join().unwrap(), Ok(Outcome::Changed));
        assert!(line_of(&path, "carl").ends_with(" nologin"));
    }

    #[test]
    fn concurrent_writers_lose_no_update() {
        let dir = TempDir::new().unwrap();
        let (_, path) = dir_file(&dir, "");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let p = path.clone();
                std::thread::spawn(move || {
                    let f = PasswdFile::with_params(&p, Params::new(8, 1, 1, Some(HASH_BYTES)).unwrap());
                    for j in 0..5 {
                        req(&f, serde_json::json!({"op": "add", "username": format!("u{i}-{j}@example.com"), "password": "secret-1"})).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let Outcome::Listed(v) = PasswdFile::new(&path).handle(br#"{"op": "list"}"#).unwrap() else { panic!() };
        assert_eq!(v["users"].as_array().unwrap().len(), 40);
    }

    #[test]
    fn cli_checks_its_arguments() {
        assert_eq!(run_cli(&[]), 3);
        assert_eq!(run_cli(&["ldap".into(), "/x".into()]), 3);
        assert_eq!(run_cli(&["passwd-file".into(), "/x".into(), "extra".into()]), 3);
    }

    /// The helper opens `server.sqlite` itself, not through the server's pool:
    /// revoking must still find the invitation (its query uses `rave_lower`).
    #[test]
    fn revoking_invitations_works_on_the_helpers_own_connection() {
        use crate::db::server::{self, NewSsoInvitation};
        let dir = TempDir::new().unwrap();
        let data = dir.path().to_str().unwrap().to_string();
        let db = server::ServerDb::open(&data).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(server::with_server_db(&db, |c| {
            server::create_sso_invitation(
                c,
                NewSsoInvitation {
                    id: "i1".into(),
                    token_sha256: "h1".into(),
                    login: "Örjan@example.com".into(),
                    provider_id: "idp".into(),
                    created_by: "admin@example.com".into(),
                    created_at: 100,
                    expires_at: 200,
                    created_user: false,
                },
            )
        }))
        .unwrap();
        drop(db);
        let path = dir.path().join("server.sqlite");
        assert_eq!(revoke_invitations_in(&path, "örjan@example.com", 150), Ok(1));
        let conn = rusqlite::Connection::open(&path).unwrap();
        let revoked: Option<i64> = conn.query_row("SELECT revoked_at FROM sso_invitations WHERE id = 'i1'", [], |r| r.get(0)).unwrap();
        assert_eq!(revoked, Some(150));
    }
}
