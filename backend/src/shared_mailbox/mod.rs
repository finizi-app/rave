//! Shared mailboxes (board #122, discussion #125): one mailbox several users
//! see in Mail, with one read state, without a login of its own to share.
//!
//! - The mailbox is **a user of the bundled mail server nobody signs in as**
//!   (its *owner*, `team@example.com`), added through the user directory
//!   helper with a random password only Rave knows (sealed in the server
//!   database, `DATA_DIR/shared_mailbox.key`). Its Maildir, Sieve script,
//!   quota and Rave data directory are a user's, so delivery over LMTP,
//!   connected accounts (fetching), export and deletion work as for anyone.
//!   Rave refuses the owner's sign-in (`routes::auth`).
//! - Members reach it through Dovecot's **shared namespace**,
//!   `shared/<owner>/…` (the mailbox's Inbox is `shared/<owner>` itself),
//!   with their own IMAP login: Dovecot's `acl` plugin decides what each sees
//!   and may change, from the rights Rave sets through the doveadm API
//!   ([`rights`]). Rave never reads the mailbox as the owner for a member.
//! - Membership is in `server.sqlite` (V019). Read members read and mark read
//!   or unread (the read state is the mailbox's); send members also change,
//!   file, delete, and send as the mailbox's connected accounts' addresses.
//! - Sending: the member has an identity per address the mailbox sends as
//!   (`identities.shared_mailbox_id`, V154, kept by [`sync_member`]); a send
//!   through it is authorised against `server.sqlite` at send time
//!   ([`send_credentials`]) and goes out through the owner's connected
//!   account. The copy goes to the mailbox's Sent.
//! - Removing a member ([`remove_member`]): no member from the first step
//!   (`revoking`: nothing served or sent), then the rights go in Dovecot (or
//!   the hourly [`reconcile_all`] retries), their pooled IMAP sessions are
//!   dropped, and the mailbox's folders, messages, index entries, identities
//!   and unsent mail as it leave their data.
//! - Phase 1: administrators create mailboxes, set members and connect the
//!   mailbox's accounts (`routes::shared_mailboxes`). Only on the bundled
//!   Dovecot (stack, all-in-one, LXC): elsewhere the feature is off.

pub mod names;
pub mod rights;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use rand::RngCore;

use crate::config::AppConfig;
use crate::db;
use crate::db::shared_mailboxes::{self as store, Role, SharedDbError, SharedMailbox};
use crate::realtime::events::MailEvent;
use crate::secret_box::SecretBox;
use crate::users::doveadm::{Doveadm, DoveadmError};
use crate::users::shutdown::UserServices;

pub use names::{Kind, SharedRoot, is_shared, root_of};

/// The longest name a mailbox may have (characters).
pub const MAX_NAME: usize = 60;

/// What the shared mailboxes need: the user directory, the doveadm API and
/// the per-user services (a member's data, their sessions).
#[derive(Clone)]
pub struct Ctx {
    pub config: Arc<AppConfig>,
    pub users: UserServices,
    pub doveadm: Option<Doveadm>,
}

impl Ctx {
    pub fn from_app(svc: &crate::routes::AppServices) -> Self {
        Self { config: svc.config.clone(), users: UserServices::from_app(svc), doveadm: Doveadm::from_config(&svc.config) }
    }

    fn doveadm(&self) -> Result<&Doveadm, SharedError> {
        self.doveadm.as_ref().ok_or(SharedError::Unavailable)
    }
}

#[derive(Debug)]
pub enum SharedError {
    /// Not on this server (see [`available`]).
    Unavailable,
    NotFound,
    /// Not a login a mailbox can have.
    InvalidLogin,
    /// A user or a mailbox with this login exists.
    Exists,
    InvalidName,
    /// Not someone who can be a member (`detail`: why, for the log).
    InvalidMember(String),
    MemberLimit,
    Directory(crate::auth::password_change::ChangeError),
    Mail(DoveadmError),
    Db(String),
}

impl std::fmt::Display for SharedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SharedError::Unavailable => write!(f, "shared mailboxes are not available on this server"),
            SharedError::NotFound => write!(f, "no such shared mailbox"),
            SharedError::InvalidLogin => write!(f, "not a valid address for a shared mailbox"),
            SharedError::Exists => write!(f, "a user or shared mailbox with this address exists"),
            SharedError::InvalidName => write!(f, "not a valid name"),
            SharedError::InvalidMember(why) => write!(f, "cannot be a member: {why}"),
            SharedError::MemberLimit => write!(f, "too many members"),
            SharedError::Directory(e) => write!(f, "user directory: {e:?}"),
            SharedError::Mail(e) => write!(f, "{e}"),
            SharedError::Db(e) => write!(f, "{e}"),
        }
    }
}

impl From<SharedDbError> for SharedError {
    fn from(e: SharedDbError) -> Self {
        match e {
            SharedDbError::Exists => SharedError::Exists,
            SharedDbError::MemberLimit => SharedError::MemberLimit,
            e => SharedError::Db(e.to_string()),
        }
    }
}

impl From<DoveadmError> for SharedError {
    fn from(e: DoveadmError) -> Self {
        SharedError::Mail(e)
    }
}

async fn server_db<F, T>(ctx: &Ctx, f: F) -> Result<T, SharedError>
where
    F: FnOnce(&rusqlite::Connection) -> Result<T, SharedDbError> + Send + 'static,
    T: Send + 'static,
{
    on(&ctx.users.server_db, f).await
}

async fn on<F, T>(server: &db::server::ServerDb, f: F) -> Result<T, SharedError>
where
    F: FnOnce(&rusqlite::Connection) -> Result<T, SharedDbError> + Send + 'static,
    T: Send + 'static,
{
    Ok(db::server::with_server_db_as(server, f).await?)
}

// --- The owner's password ------------------------------------------------------

static SEALER: OnceLock<SecretBox> = OnceLock::new();

/// Load (or create) `DATA_DIR/shared_mailbox.key`; the owners' passwords are
/// sealed with a key derived from it, each bound to its login.
pub fn init(data_dir: &str) -> Result<(), String> {
    let key = crate::link_proxy::load_or_create_key_file(data_dir, "shared_mailbox.key")?;
    let _ = SEALER.set(SecretBox::derive(&key, "shared-mailbox-owner", false));
    Ok(())
}

fn sealer() -> Option<&'static SecretBox> {
    #[cfg(test)]
    return Some(SEALER.get_or_init(|| SecretBox::derive(&[7u8; 32], "shared-mailbox-owner", false)));
    #[cfg(not(test))]
    SEALER.get()
}

fn aad(login: &str) -> String {
    format!("shared-mailbox|{login}")
}

/// The owner's password, for what Rave does as the mailbox (its connected
/// accounts, an administrator acting for it): never a member's reading.
pub fn owner_password(mailbox: &SharedMailbox) -> Option<String> {
    let (plain, _) = sealer()?.open(&aad(&mailbox.login), &mailbox.password_enc)?;
    String::from_utf8(plain).ok()
}

fn new_password() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

// --- Availability ----------------------------------------------------------------

/// Whether a probe found the shared namespace lately (it is asked again after this).
const PROBE_TTL: Duration = Duration::from_secs(300);
static PROBE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

/// Whether this server can have shared mailboxes: the user directory and
/// the doveadm API are set (the bundled mail server), not the demo, and the
/// mail server has the `acl` plugin (the shared namespace comes with it;
/// asked with `aclGet` on `probe_login`'s INBOX, a user that exists).
pub async fn available(ctx: &Ctx, probe_login: &str) -> bool {
    if ctx.config.demo.mode || ctx.config.user_directory_command.is_none() {
        return false;
    }
    let Some(doveadm) = &ctx.doveadm else { return false };
    if let Some((at, ok)) = *PROBE.lock().unwrap_or_else(|e| e.into_inner())
        && at.elapsed() < PROBE_TTL
    {
        return ok;
    }
    let ok = match doveadm.acl_get(probe_login, "INBOX").await {
        Ok(_) => true,
        // A user it cannot find says nothing about the plugin: ask next time.
        Err(DoveadmError::NoUser) => return true,
        Err(e) => {
            tracing::info!(error = %e, "Shared mailboxes: the mail server has no ACLs (an older configuration?)");
            false
        }
    };
    *PROBE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), ok));
    ok
}

// --- Checks ----------------------------------------------------------------------

/// An owner's login: lower case, an address without `%` (a LIST wildcard)
/// or anything else that is not a plain address character. The directory
/// helper checks it again (LOGIN_RE).
pub fn clean_owner_login(raw: &str) -> Option<String> {
    let login = raw.trim().to_lowercase();
    let (local, domain) = login.split_once('@')?;
    let ok_local = !local.is_empty()
        && local.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._+-".contains(c))
        && local.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let ok_domain = domain.contains('.')
        && !domain.starts_with(['.', '-'])
        && !domain.ends_with(['.', '-'])
        && !domain.contains("..")
        && domain.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-');
    (ok_local && ok_domain && login.len() <= 254 && !login.contains("..")).then_some(login)
}

/// A name for members to see: trimmed, 1–60 characters, no control characters.
pub fn clean_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    (!name.is_empty() && name.chars().count() <= MAX_NAME && !name.chars().any(char::is_control)).then(|| name.to_string())
}

/// The users of the directory, lower case (who can be a member).
async fn directory_users(ctx: &Ctx) -> Result<Vec<String>, SharedError> {
    let out = crate::routes::admin::directory(&ctx.config, serde_json::json!({ "op": "list" }))
        .await
        .map_err(SharedError::Directory)?;
    #[derive(serde::Deserialize)]
    struct U {
        username: String,
    }
    #[derive(serde::Deserialize)]
    struct L {
        users: Vec<U>,
    }
    let list: L = serde_json::from_str(&out).map_err(|e| SharedError::Db(format!("unreadable user list: {e}")))?;
    Ok(list.users.into_iter().map(|u| u.username.to_lowercase()).collect())
}

// --- The owners Rave knows ---------------------------------------------------------

/// Read the mailboxes into [`names`]' copy (at start and after a change).
pub async fn refresh_owners(ctx: &Ctx) -> Result<(), SharedError> {
    let (all, members) = server_db(ctx, |c| Ok((store::list(c)?, store::all_members(c)?))).await?;
    let owner = |id: i64| all.iter().find(|m| m.id == id && m.disabled_at.is_none()).map(|m| m.login.clone());
    names::set_members(members.iter().filter(|m| !m.revoking).filter_map(|m| Some((owner(m.mailbox_id)?, m.login.clone(), m.role))));
    // A deleted mailbox stays known (refused to everyone) until it is purged.
    names::set_owners(all.iter().map(|m| (m.login.clone(), m.id, m.name.clone(), m.disabled_at.is_none())));
    Ok(())
}

// --- Mailboxes ------------------------------------------------------------------------

/// A new shared mailbox: the owner in the directory with a random password,
/// its special folders, the row. Undone when a later step fails.
pub async fn create(ctx: &Ctx, admin: &str, login: &str, name: &str) -> Result<SharedMailbox, SharedError> {
    let doveadm = ctx.doveadm()?.clone();
    let login = clean_owner_login(login).ok_or(SharedError::InvalidLogin)?;
    let name = clean_name(name).ok_or(SharedError::InvalidName)?;
    if login.eq_ignore_ascii_case(ctx.config.mail_proxy_login.trim()) {
        return Err(SharedError::InvalidLogin);
    }
    let password = new_password();
    let sealed = sealer().ok_or(SharedError::Unavailable)?.seal(&aad(&login), password.as_bytes());
    let input = serde_json::json!({ "op": "add", "username": login, "password": password });
    match crate::routes::admin::directory(&ctx.config, input).await {
        Ok(_) => {}
        Err(crate::auth::password_change::ChangeError::Exists) => return Err(SharedError::Exists),
        Err(e) => return Err(SharedError::Directory(e)),
    }
    let undo_owner = |ctx: Ctx, login: String| async move {
        let input = serde_json::json!({ "op": "delete", "username": login });
        if let Err(e) = crate::routes::admin::directory(&ctx.config, input).await {
            tracing::error!(error = ?e, "Shared mailbox: could not remove the half-made owner from the user directory");
        }
    };
    // The mail server must have the shared namespace (ACLs come with it).
    let folders: Vec<String> = Kind::SPECIAL.iter().map(|k| k.folder().to_string()).collect();
    for f in &folders {
        // Made now so that their rights can be set (an existing one is fine).
        let _ = doveadm.create_folder(&login, f).await;
    }
    if let Err(e) = doveadm.acl_get(&login, "INBOX").await {
        tracing::warn!(error = %e, "Shared mailbox: the mail server has no ACLs; not created");
        undo_owner(ctx.clone(), login.clone()).await;
        return Err(SharedError::Unavailable);
    }
    // Its own data (activity log, connected accounts), as a user's at first sign-in.
    let (data_dir, h) = (ctx.users.data_dir.clone(), ctx.config.user_hash(&login));
    if !matches!(tokio::task::spawn_blocking(move || crate::auth::user_data::provision_user_data(&data_dir, &h)).await, Ok(Ok(_))) {
        undo_owner(ctx.clone(), login.clone()).await;
        return Err(SharedError::Db("the mailbox's data directory could not be made".into()));
    }
    let (l, n, hash, by, now) =
        (login.clone(), name.clone(), ctx.config.user_hash(&login), admin.to_string(), chrono::Utc::now().timestamp());
    let created = server_db(ctx, move |c| {
        let id = store::create(c, &l, &hash, &n, &sealed, now, &by)?;
        store::get(c, id).map(|m| m.expect("just made"))
    })
    .await;
    let mailbox = match created {
        Ok(m) => m,
        Err(e) => {
            undo_owner(ctx.clone(), login.clone()).await;
            return Err(e);
        }
    };
    names::note_owner(&mailbox.login, mailbox.id, &mailbox.name);
    tracing::info!(admin = %admin, mailbox = %mailbox.login, "Shared mailbox created");
    Ok(mailbox)
}

pub async fn rename(ctx: &Ctx, id: i64, name: &str) -> Result<SharedMailbox, SharedError> {
    let name = clean_name(name).ok_or(SharedError::InvalidName)?;
    let mailbox = server_db(ctx, move |c| {
        if !store::rename(c, id, &name)? {
            return Ok(None);
        }
        store::get(c, id)
    })
    .await?
    .filter(|m| m.disabled_at.is_none())
    .ok_or(SharedError::NotFound)?;
    names::note_owner(&mailbox.login, mailbox.id, &mailbox.name);
    for m in server_db(ctx, move |c| store::members(c, id)).await? {
        ctx.users.event_bus.publish(&ctx.config.user_hash(&m.login), MailEvent::FolderUpdated { folder: None }).await;
    }
    Ok(mailbox)
}

/// A mailbox that is not deleted.
pub async fn get_active(ctx: &Ctx, id: i64) -> Result<SharedMailbox, SharedError> {
    server_db(ctx, move |c| store::get(c, id)).await?.filter(|m| m.disabled_at.is_none()).ok_or(SharedError::NotFound)
}

/// Delete a mailbox: no member from now on (each removed as
/// [`remove_member`] does), and the owner into the users' deletion flow
/// (sign-in off, Rave's data gone now, the mail purged after the grace
/// period; `users::deletion::purge_user` then forgets the mailbox).
pub async fn delete(svc: &crate::routes::AppServices, ctx: &Ctx, admin: &str, id: i64) -> Result<i64, SharedError> {
    let mailbox = get_active(ctx, id).await?;
    let now = chrono::Utc::now().timestamp();
    server_db(ctx, move |c| store::disable(c, id, now)).await?;
    names::note_owner_deleted(&mailbox.login);
    let members = server_db(ctx, move |c| store::members(c, id)).await?;
    for m in &members {
        server_db(ctx, {
            let l = m.login.clone();
            move |c| store::mark_revoking(c, id, &l)
        })
        .await?;
    }
    // Every right goes (no active members now); retried hourly if Dovecot is down.
    if let Err(e) = reconcile_mailbox(ctx, &mailbox).await {
        tracing::warn!(error = %e, "Shared mailbox: rights not removed yet; tried again by the hourly pass");
    }
    for m in &members {
        after_removal(ctx, &mailbox, &m.login).await;
    }
    let started = crate::users::deletion::begin(svc, &mailbox.login).await.map_err(|e| match e {
        crate::users::deletion::BeginError::Directory(e) => SharedError::Directory(e),
        crate::users::deletion::BeginError::Mark(e) => SharedError::Db(e),
    })?;
    tracing::info!(admin = %admin, mailbox = %mailbox.login, "Shared mailbox deleted (mail kept for the grace period)");
    Ok(started)
}

// --- Members -------------------------------------------------------------------------

/// Add a member or change their role. The rights are set before this
/// returns; a new member whose rights could not be set is not added.
pub async fn set_member(ctx: &Ctx, admin: &str, id: i64, login: &str, role: Role) -> Result<(), SharedError> {
    let mailbox = get_active(ctx, id).await?;
    let login = crate::routes::admin::clean_login(login).map_err(|_| SharedError::InvalidMember("not a login".into()))?;
    if login == mailbox.login {
        return Err(SharedError::InvalidMember("the mailbox itself".into()));
    }
    if login.eq_ignore_ascii_case(ctx.config.mail_proxy_login.trim()) {
        return Err(SharedError::InvalidMember("its mail is on another server (MAIL_PROXY_LOGIN)".into()));
    }
    let l = login.clone();
    if server_db(ctx, move |c| store::is_owner(c, &l)).await? {
        return Err(SharedError::InvalidMember("a shared mailbox".into()));
    }
    if !directory_users(ctx).await?.contains(&login) {
        return Err(SharedError::InvalidMember("not a user of this server".into()));
    }
    let (l, by, now) = (login.clone(), admin.to_string(), chrono::Utc::now().timestamp());
    let before = server_db(ctx, move |c| {
        let before = store::members(c, id)?.into_iter().find(|m| m.login == l && !m.revoking).map(|m| m.role);
        store::set_member(c, id, &l, role, now, &by)?;
        Ok(before)
    })
    .await?;
    // Fewer rights count from now on, before Dovecot has them (the hourly
    // pass finishes a demotion it missed); more only once it has.
    let demoted = before == Some(Role::Send) && role == Role::Read;
    if demoted {
        names::note_member(&mailbox.login, &login, Some(role));
    }
    if let Err(e) = reconcile_mailbox(ctx, &mailbox).await {
        let (l, by) = (login.clone(), admin.to_string());
        match before {
            // Not added after all (the rights could not be set).
            None => {
                let _ = server_db(ctx, move |c| {
                    store::mark_revoking(c, id, &l)?;
                    store::forget_revoked(c, id, &l)
                })
                .await;
            }
            // Not promoted after all.
            Some(prev) if !demoted && prev != role => {
                let _ = server_db(ctx, move |c| store::set_member(c, id, &l, prev, now, &by)).await;
            }
            Some(_) => {}
        }
        return Err(e);
    }
    names::note_member(&mailbox.login, &login, Some(role));
    if demoted {
        // An open connection must not go on with the old rights.
        close_connections(ctx, &login).await;
    }
    let hashes = member_hashes(ctx, &login).await;
    for hash in &hashes {
        sync_member(ctx, &login, hash).await;
    }
    let hash = hashes[0].clone();
    if before.is_none() {
        notify_inbox(ctx, &hash, &mailbox).await;
    }
    let what = match before {
        None => format!("{login} added ({})", role.as_str()),
        Some(r) if r != role => format!("{login}: {} → {}", r.as_str(), role.as_str()),
        Some(_) => format!("{login} unchanged ({})", role.as_str()),
    };
    log_owner(ctx, &mailbox, "member", &what).await;
    for hash in &hashes {
        ctx.users.event_bus.publish(hash, MailEvent::FolderUpdated { folder: None }).await;
    }
    Ok(())
}

/// Remove a member, in this order: no member (nothing served or sent from
/// now on), the rights gone in Dovecot (else the hourly pass retries; Rave
/// refuses the folders meanwhile), their kept IMAP sessions dropped, the
/// mailbox gone from their data, and their open apps told.
pub async fn remove_member(ctx: &Ctx, id: i64, login: &str) -> Result<(), SharedError> {
    let mailbox = server_db(ctx, move |c| store::get(c, id)).await?.ok_or(SharedError::NotFound)?;
    let l = login.trim().to_lowercase();
    let was = server_db(ctx, move |c| store::mark_revoking(c, id, &l)).await?;
    if !was {
        return Err(SharedError::NotFound);
    }
    names::note_member(&mailbox.login, login, None);
    if let Err(e) = reconcile_mailbox(ctx, &mailbox).await {
        tracing::warn!(error = %e, "Shared mailbox: rights not removed yet; the member is refused meanwhile and the hourly pass retries");
    }
    after_removal(ctx, &mailbox, login).await;
    log_owner(ctx, &mailbox, "member", &format!("{login} removed")).await;
    Ok(())
}

/// Steps 2 (sessions) to 4 of a removal, for one member.
async fn after_removal(ctx: &Ctx, mailbox: &SharedMailbox, login: &str) {
    let login = login.trim().to_lowercase();
    close_connections(ctx, &login).await;
    for hash in member_hashes(ctx, &login).await {
        if has_data(ctx, &hash)
            && let Err(e) = drop_mailbox_data(ctx, &hash, &mailbox.login, mailbox.id).await
        {
            tracing::warn!(error = %e, "Shared mailbox: a removed member's copy is not cleaned up yet (at their next sign-in)");
        }
        ctx.users.event_bus.publish(&hash, MailEvent::FolderUpdated { folder: None }).await;
    }
}

/// After a member's rights shrank: Rave's kept sessions dropped (those in
/// use are not kept after), and every open IMAP connection of theirs closed
/// by the mail server (`doveadm kick`), Rave's IDLE and other apps' too.
async fn close_connections(ctx: &Ctx, login: &str) {
    ctx.users.imap_client.forget_account(login);
    if let Some(doveadm) = &ctx.doveadm
        && let Err(e) = doveadm.kick(login).await
    {
        tracing::warn!(error = %e, "Shared mailbox: a member's open connections were not closed");
    }
}

/// The member's data directories (every spelling of the login, as the
/// users' deletion finds them); the first is the one they sign in to.
async fn member_hashes(ctx: &Ctx, login: &str) -> Vec<String> {
    crate::routes::admin::hashes_of(&ctx.config, &ctx.users.server_db, login).await
}

/// Remove `login` from every mailbox (their account is deleted or disabled).
pub async fn remove_memberships(ctx: &Ctx, login: &str) {
    let l = login.trim().to_lowercase();
    let ids: Vec<i64> = match server_db(ctx, store::all_members).await {
        Ok(all) => all.into_iter().filter(|m| m.login == l).map(|m| m.mailbox_id).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "Shared mailboxes: could not read the memberships of a removed user");
            return;
        }
    };
    for id in ids {
        if let Err(e) = remove_member(ctx, id, login).await {
            tracing::warn!(error = %e, "Shared mailboxes: could not remove a deleted user's membership");
        }
    }
}

// --- Rights ------------------------------------------------------------------------------

/// Bring the rights on every folder of the mailbox to what its members say,
/// and forget the members whose rights are gone. A deleted mailbox keeps
/// nobody's.
pub async fn reconcile_mailbox(ctx: &Ctx, mailbox: &SharedMailbox) -> Result<(), SharedError> {
    reconcile_with(&ctx.users.server_db, ctx.doveadm()?, mailbox).await
}

/// [`reconcile_mailbox`] with only the databases and the API (the purge job).
pub async fn reconcile_with(server: &db::server::ServerDb, doveadm: &Doveadm, mailbox: &SharedMailbox) -> Result<(), SharedError> {
    let id = mailbox.id;
    let mut members = on(server, move |c| store::members(c, id)).await?;
    if mailbox.disabled_at.is_some() {
        members.iter_mut().for_each(|m| m.revoking = true);
    }
    let folders = doveadm.folder_names(&mailbox.login).await?;
    let current = doveadm.acl_get_many(&mailbox.login, &folders).await?;
    let changes = rights::reconcile(&folders, &current, &members);
    doveadm.acl_apply(&mailbox.login, &changes).await?;
    for m in members.into_iter().filter(|m| m.revoking) {
        on(server, move |c| store::forget_revoked(c, id, &m.login)).await?;
    }
    Ok(())
}

/// Before a user's mail is purged: their rights in every shared mailbox go
/// (their data is gone already), and a purged mailbox's owner is forgotten.
pub async fn on_purge(server: &db::server::ServerDb, doveadm: &Doveadm, login: &str) -> Result<(), String> {
    let l = login.trim().to_lowercase();
    let (all, members) = on(server, |c| Ok((store::list(c)?, store::all_members(c)?))).await.map_err(|e| e.to_string())?;
    for m in members.into_iter().filter(|m| m.login == l) {
        let (id, who) = (m.mailbox_id, m.login.clone());
        on(server, move |c| store::mark_revoking(c, id, &who)).await.map_err(|e| e.to_string())?;
        if let Some(mailbox) = all.iter().find(|b| b.id == m.mailbox_id) {
            reconcile_with(server, doveadm, mailbox).await.map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// After a user was purged: when it was a shared mailbox's owner, the
/// mailbox and its members are forgotten.
pub async fn after_purge(server: &db::server::ServerDb, login: &str) -> Result<(), String> {
    let l = login.trim().to_lowercase();
    names::forget_owner(&l);
    on(server, move |c| store::delete_by_login(c, &l)).await.map(|_| ()).map_err(|e| e.to_string())
}

/// Every mailbox's rights (at start and hourly): folders made since (by a
/// filter, an import) get them, and removals Dovecot missed are finished.
pub async fn reconcile_all(ctx: &Ctx) {
    if ctx.doveadm.is_none() {
        return;
    }
    let all = match server_db(ctx, store::list).await {
        Ok(all) => all,
        Err(e) => {
            tracing::warn!(error = %e, "Shared mailboxes: could not read the mailboxes");
            return;
        }
    };
    for mailbox in &all {
        if let Err(e) = reconcile_mailbox(ctx, mailbox).await {
            tracing::warn!(mailbox = %mailbox.login, error = %e, "Shared mailboxes: rights not brought up to date");
        }
    }
    // Rave's copy as the database has it now (removals finished, roles
    // changed while Dovecot was down), mailbox by mailbox.
    match server_db(ctx, store::all_members).await {
        Ok(members) => {
            for mailbox in &all {
                let active = mailbox.disabled_at.is_none();
                let of = members
                    .iter()
                    .filter(|m| active && m.mailbox_id == mailbox.id && !m.revoking)
                    .map(|m| (m.login.clone(), m.role));
                names::put_owner(&mailbox.login, mailbox.id, &mailbox.name, active, of);
            }
        }
        Err(e) => tracing::warn!(error = %e, "Shared mailboxes: could not read the members"),
    }
}

/// The services [`spawn`] was given, for code without them at hand (the
/// outbox worker's sends, a member's folder changes).
static GLOBAL: OnceLock<Ctx> = OnceLock::new();

pub fn global() -> Option<&'static Ctx> {
    GLOBAL.get()
}

/// [`send_credentials`] with the server database [`spawn`] was given: a
/// shared identity never sends without it (nor with the member's own login).
pub async fn send_credentials_now(
    pools: &db::pool::DbPoolManager,
    config: &AppConfig,
    mailbox_id: i64,
    member: &str,
    email: &str,
) -> Result<crate::smtp::types::SmtpCredentials, crate::error::AppError> {
    let Some(server) = GLOBAL.get().map(|c| &c.users.server_db) else {
        return Err(crate::error::AppError::ServiceUnavailable("Shared mailboxes are not available".into())
            .with_code(crate::error::codes::SHARED_MAILBOX_UNAVAILABLE));
    };
    send_credentials(server, pools, config, mailbox_id, member, email).await
}

/// [`record_send`] with the server database [`spawn`] was given.
pub async fn record_send_now(pools: &db::pool::DbPoolManager, mailbox_id: i64, member: &str, subject: &str) {
    if let Some(server) = GLOBAL.get().map(|c| &c.users.server_db) {
        record_send(pools, server, mailbox_id, member, subject).await;
    }
}

/// At start, before anything is served: the owners into memory (until they
/// are, no shared folder is served; retried every 30 s), then every hour the
/// rights.
pub async fn start(ctx: Ctx) {
    let _ = GLOBAL.set(ctx.clone());
    let mut loaded = match refresh_owners(&ctx).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "Shared mailboxes: could not read the mailboxes; their folders are refused until they are");
            false
        }
    };
    tokio::spawn(async move {
        while !loaded {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if crate::shutdown::is_requested() {
                return;
            }
            loaded = refresh_owners(&ctx).await.is_ok();
        }
        if ctx.doveadm.is_none() || ctx.config.user_directory_command.is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut every = tokio::time::interval(Duration::from_secs(3600));
        loop {
            every.tick().await;
            if crate::shutdown::is_requested() {
                return;
            }
            reconcile_all(&ctx).await;
        }
    });
}

/// Each mailbox's own IMAP login (its sealed password), for what its
/// connected accounts do on it without an admin's request: putting spam in
/// Junk, *Import the whole account* (`FetchService::note_session`). At start.
pub async fn owner_logins(ctx: &Ctx) -> Vec<(String, crate::imap::client::ImapCredentials)> {
    let Some(host) = ctx.config.imap_host.clone() else { return Vec::new() };
    let Ok(all) = server_db(ctx, store::list).await else { return Vec::new() };
    all.into_iter()
        .filter(|m| m.disabled_at.is_none() && has_data(ctx, &m.user_hash))
        .filter_map(|m| {
            let password = owner_password(&m)?;
            let creds = crate::imap::client::ImapCredentials {
                host: host.clone(),
                port: ctx.config.imap_port,
                tls: ctx.config.tls_enabled,
                email: m.login.clone(),
                password,
            };
            Some((m.user_hash, creds))
        })
        .collect()
}

/// A top-level folder of the mailbox, which members cannot make themselves
/// (Dovecot checks the right to create on the parent, and the top has
/// none): made as the owner, then given the members' rights.
pub async fn create_top_folder(ctx: &Ctx, mailbox: &SharedMailbox, owner_folder: &str) -> Result<(), SharedError> {
    ctx.doveadm()?.create_folder(&mailbox.login, owner_folder).await?;
    reconcile_mailbox(ctx, mailbox).await
}

// --- A member's data --------------------------------------------------------------------

fn has_data(ctx: &Ctx, user_hash: &str) -> bool {
    db::pool::valid_user_hash(user_hash) && std::path::Path::new(&ctx.users.data_dir).join(user_hash).join("db.sqlite").exists()
}

/// The member's identities for the mailboxes they may send as (one per
/// address the mailbox's connected accounts send as), none for the others,
/// and nothing cached of mailboxes they are no longer in. At sign-in and
/// after changes. Only for a member with data (asking would create it).
pub async fn sync_member(ctx: &Ctx, login: &str, user_hash: &str) {
    if !has_data(ctx, user_hash) {
        return;
    }
    let l = login.trim().to_lowercase();
    let (mine, all) = match server_db(ctx, move |c| Ok((store::memberships(c, &l)?, store::list(c)?))).await {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!(error = %e, "Shared mailboxes: could not read the memberships");
            return;
        }
    };
    for mailbox in &all {
        let role = mine.iter().find(|(m, _)| m.id == mailbox.id).map(|(_, r)| *r);
        let addresses = match role {
            Some(Role::Send) => sending_addresses(ctx, mailbox).await,
            _ => Vec::new(),
        };
        let (id, keep) = (mailbox.id, addresses.iter().map(|(e, _)| e.clone()).collect::<Vec<_>>());
        let synced = db::pool::with_user_db(&ctx.users.db_pool_manager, user_hash, move |c| {
            for (email, name) in &addresses {
                db::identities::ensure_shared_identity(c, id, email, name).map_err(|e| e.to_string())?;
            }
            db::identities::remove_shared_identities(c, id, &keep).map_err(|e| e.to_string())
        })
        .await;
        if let Err(e) = synced {
            tracing::warn!(error = %e, "Shared mailboxes: a member's identities are not up to date");
        }
        if role.is_none()
            && let Err(e) = drop_mailbox_data(ctx, user_hash, &mailbox.login, mailbox.id).await
        {
            tracing::warn!(error = %e, "Shared mailboxes: a former member's copy is not cleaned up");
        }
    }
}

/// An account was connected for `login` outside the routes acting as a
/// mailbox (the provider's sign-in callback): when `login` is a shared
/// mailbox, its members' identities follow.
pub async fn account_connected(login: &str) {
    let Some(ctx) = global() else { return };
    let Some(root) = names::root_of(&format!("{}{}", names::PREFIX, login.trim().to_lowercase())) else { return };
    if names::root_by_id(root.mailbox_id).is_some() {
        sync_members(ctx, root.mailbox_id).await;
    }
}

/// Every member's identities of the mailbox (its connected accounts changed).
pub async fn sync_members(ctx: &Ctx, mailbox_id: i64) {
    let Ok(members) = server_db(ctx, move |c| store::members(c, mailbox_id)).await else { return };
    for m in members.into_iter().filter(|m| !m.revoking) {
        for hash in member_hashes(ctx, &m.login).await {
            sync_member(ctx, &m.login, &hash).await;
        }
    }
}

/// The addresses the mailbox sends as: its identities with a server of
/// their own (a connected account with sending on), with their names.
async fn sending_addresses(ctx: &Ctx, mailbox: &SharedMailbox) -> Vec<(String, String)> {
    if !has_data(ctx, &mailbox.user_hash) {
        return Vec::new();
    }
    db::pool::with_user_db(&ctx.users.db_pool_manager, &mailbox.user_hash, |c| {
        let routes = crate::smtp::identity::all(c)?;
        Ok(db::identities::list_identities(c)?
            .into_iter()
            .filter(|i| routes.contains_key(&i.id))
            .map(|i| (i.email, i.display_name))
            .collect())
    })
    .await
    .unwrap_or_default()
}

/// New mail in the mailbox's Inbox notifies the new member (push on); the
/// unread badge leaves it out (`unread_badge`).
async fn notify_inbox(ctx: &Ctx, user_hash: &str, mailbox: &SharedMailbox) {
    if !has_data(ctx, user_hash) {
        return;
    }
    let inbox = format!("{}{}", names::PREFIX, mailbox.login);
    let _ = db::pool::with_user_db(&ctx.users.db_pool_manager, user_hash, move |c| {
        let mut folders = db::notification_preferences::get_preferences(c)?.folders;
        if !folders.contains(&inbox) {
            folders.push(inbox);
        }
        let change = db::notification_preferences::UpdateNotificationPreferences { folders: Some(folders), ..Default::default() };
        db::notification_preferences::update_preferences(c, &change).map(|_| ())
    })
    .await;
}

/// Everything of the mailbox in a member's data: its folders and their
/// messages (bodies, parts, pins), their index entries, the identities and
/// the unsent mail as it, and its folders in the notification settings.
async fn drop_mailbox_data(ctx: &Ctx, user_hash: &str, owner: &str, mailbox_id: i64) -> Result<(), String> {
    let root = SharedRoot { mailbox_id, owner: owner.to_string(), name: String::new() };
    let folders: Vec<(String, Vec<u32>)> = db::pool::with_user_db(&ctx.users.db_pool_manager, user_hash, {
        let root = root.clone();
        move |c| {
            let mut out = Vec::new();
            for f in db::folders::get_all_folders(c)?.into_iter().filter(|f| root.contains(&f.name)) {
                let uids = db::messages::get_all_uids(c, &f.name)?;
                out.push((f.name, uids));
            }
            Ok(out)
        }
    })
    .await?;
    if folders.iter().any(|(_, uids)| !uids.is_empty())
        && let Ok(index) = ctx.users.search_engine.open_user_index(user_hash)
    {
        for (folder, uids) in &folders {
            if let Err(e) = index.delete_messages(folder, uids) {
                tracing::warn!(error = %e, "Shared mailboxes: index entries not removed");
            }
        }
    }
    let names: Vec<String> = folders.into_iter().map(|(f, _)| f).collect();
    db::pool::with_user_db(&ctx.users.db_pool_manager, user_hash, move |c| {
        db::identities::remove_shared_identities(c, mailbox_id, &[]).map_err(|e| e.to_string())?;
        for f in &names {
            db::folders::delete_folder_and_messages(c, f)?;
        }
        let prefs = db::notification_preferences::get_preferences(c)?;
        if prefs.folders.iter().any(|f| root.contains(f)) {
            let folders = prefs.folders.into_iter().filter(|f| !root.contains(f)).collect();
            let change = db::notification_preferences::UpdateNotificationPreferences { folders: Some(folders), ..Default::default() };
            db::notification_preferences::update_preferences(c, &change)?;
        }
        Ok(())
    })
    .await
}

// --- Access ------------------------------------------------------------------------------

/// The shared mailboxes `login` is a member of: (root, role).
pub async fn memberships(server: &db::server::ServerDb, login: &str) -> Result<Vec<(SharedRoot, Role)>, String> {
    let l = login.trim().to_lowercase();
    let rows = db::server::with_server_db_as(server, move |c| store::memberships(c, &l)).await.map_err(|e: SharedDbError| e.to_string())?;
    Ok(rows.into_iter().map(|(m, role)| (SharedRoot { mailbox_id: m.id, owner: m.login, name: m.name }, role)).collect())
}

/// Whether `login` may use `folder` now: any folder outside the shared
/// mailboxes Rave manages, or one of a mailbox they are an active member of
/// (checked against the server database, not the cache: a removed member's
/// cached copy is not served even before Dovecot caught up).
pub async fn may_use(server: &db::server::ServerDb, login: &str, folder: &str) -> Result<Option<Role>, String> {
    let Some(owner) = names::owner_segment(folder) else { return Ok(Some(Role::Send)) };
    if !names::is_shared(folder) {
        // Not one of Rave's: the mail server decides, as before.
        return Ok(Some(Role::Send));
    }
    let owner = owner.to_string();
    Ok(memberships(server, login).await?.into_iter().find(|(r, _)| r.owner == owner).map(|(_, role)| role))
}

/// The transport for a member's send as `email` of shared mailbox
/// `mailbox_id`: allowed only to a member with the send role right now (a
/// removed member's scheduled mail fails here), through the mailbox's
/// connected account that sends as that address.
pub async fn send_credentials(
    server: &db::server::ServerDb,
    pools: &db::pool::DbPoolManager,
    config: &AppConfig,
    mailbox_id: i64,
    member: &str,
    email: &str,
) -> Result<crate::smtp::types::SmtpCredentials, crate::error::AppError> {
    use crate::error::{AppError, codes};
    let l = member.trim().to_lowercase();
    let (role, mailbox) = db::server::with_server_db_as(server, move |c| Ok::<_, SharedDbError>((store::role_now(c, mailbox_id, &l)?, store::get(c, mailbox_id)?)))
        .await
        .map_err(|e| AppError::InternalError(e.to_string()))?;
    match role {
        None => {
            return Err(forbidden(codes::SHARED_MAILBOX_NOT_MEMBER, "You are no longer a member of this shared mailbox"));
        }
        Some(Role::Read) => {
            return Err(forbidden(codes::SHARED_MAILBOX_READ_ONLY, "You may read this shared mailbox but not send as it"));
        }
        Some(Role::Send) => {}
    }
    let mailbox = mailbox.ok_or_else(|| AppError::NotFound("No such shared mailbox".into()))?;
    let no_account = || {
        AppError::BadRequest("The shared mailbox has no connected account that sends as this address".into())
            .with_code(codes::SHARED_MAILBOX_NO_SEND_ACCOUNT)
    };
    // No accounts connected yet: no data of its own either.
    if !std::path::Path::new(&config.data_dir).join(&mailbox.user_hash).join("db.sqlite").exists() {
        return Err(no_account());
    }
    let creds = crate::smtp::identity::credentials(pools, &mailbox.user_hash, None, email, config, crate::fetch::global().map(|f| f.as_ref())).await?;
    creds.ok_or_else(no_account)
}

/// Refuse a folder of a shared mailbox `login` is not a member of (any
/// more): 404, as for a folder that is not there.
pub fn guard(login: &str, folder: &str) -> Result<(), crate::error::AppError> {
    if names::may_open(login, folder) {
        Ok(())
    } else {
        Err(crate::error::AppError::NotFound("Folder not found".into()))
    }
}

/// [`guard`], and for a change to `folder` (move, delete, flag, file into
/// it, keywords) the right to: a member who only reads gets 403
/// `SHARED_MAILBOX_READ_ONLY`. Marking read is no change (every member may).
pub fn guard_change(login: &str, folder: &str) -> Result<(), crate::error::AppError> {
    guard(login, folder)?;
    if names::may_change(login, folder) {
        Ok(())
    } else {
        Err(forbidden(crate::error::codes::SHARED_MAILBOX_READ_ONLY, "You can read this shared mailbox but not change it"))
    }
}

/// Refuse a personal feature (snooze, mute, follow-up) on a shared
/// mailbox's folder: one member's choice would change it for all.
pub fn personal_only(folder: &str) -> Result<(), crate::error::AppError> {
    if is_shared(folder) {
        Err(crate::error::AppError::BadRequest("Not available in a shared mailbox".into())
            .with_code(crate::error::codes::SHARED_MAILBOX_PERSONAL))
    } else {
        Ok(())
    }
}

/// A refusal (403) with its code.
pub fn forbidden(code: &'static str, message: &str) -> crate::error::AppError {
    crate::error::AppError::Status { status: axum::http::StatusCode::FORBIDDEN, code, message: message.to_string() }
}

// --- The owner's activity log -------------------------------------------------------------

pub mod activity {
    /// The source of entries a shared mailbox's members caused (id: the member's login).
    pub const SOURCE: &str = "member";
    /// A member sent as the mailbox.
    pub const SEND: &str = "send";
    /// A member was added, changed or removed.
    pub const MEMBER: &str = "member";
}

/// Write to the mailbox's own activity log (who sent what, who joined).
async fn log_owner(ctx: &Ctx, mailbox: &SharedMailbox, kind: &str, summary: &str) {
    record(&ctx.users.db_pool_manager, &mailbox.user_hash, "", kind, summary).await;
}

/// An entry in a shared mailbox's activity log (`user_hash` is the owner's).
pub async fn record(pools: &db::pool::DbPoolManager, owner_hash: &str, member: &str, kind: &str, summary: &str) {
    let entry = db::activity_log::NewEntry {
        source: activity::SOURCE.into(),
        source_id: member.to_string(),
        source_name: member.to_string(),
        kind: kind.into(),
        trigger: crate::activity_log::trigger::MANUAL.into(),
        outcome: crate::activity_log::outcome::OK.into(),
        summary: crate::activity_log::clean(summary),
        checks: 1,
        details: serde_json::json!({}),
        ..Default::default()
    };
    let _ = crate::activity_log::record(pools, owner_hash, entry).await;
}

/// A member's send as a shared mailbox, in its activity log
/// (`routes::send`): the member and the subject only.
pub async fn record_send(pools: &db::pool::DbPoolManager, server: &db::server::ServerDb, mailbox_id: i64, member: &str, subject: &str) {
    let Ok(Some(mailbox)) = db::server::with_server_db_as(server, move |c| store::get(c, mailbox_id)).await.map_err(|e: SharedDbError| e) else {
        return;
    };
    record(pools, &mailbox.user_hash, member, activity::SEND, subject).await;
}

#[cfg(test)]
mod tests;
