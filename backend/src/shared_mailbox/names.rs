//! Where a shared mailbox's folders are, as its members see them, and the
//! owners Rave knows (a process-wide copy of `shared_mailboxes`, so code
//! without a database at hand can tell a shared folder from a personal one).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, RwLock};

use crate::db::shared_mailboxes::Role;

/// The namespace prefix (dovecot.conf: `prefix = shared/$user/`).
pub const PREFIX: &str = "shared/";

/// A shared mailbox's top as a member sees it: `shared/<owner>`, which is
/// also the mailbox's Inbox (Dovecot lists the owner's INBOX there; checked
/// with 2.4.5). Its folders are `shared/<owner>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedRoot {
    pub mailbox_id: i64,
    pub owner: String,
    /// What the members see it called ("Family").
    pub name: String,
}

/// The special folders of a shared mailbox (created with the owner).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Inbox,
    Sent,
    Drafts,
    Junk,
    Trash,
    Archive,
}

impl Kind {
    pub const SPECIAL: [Kind; 5] = [Kind::Sent, Kind::Drafts, Kind::Junk, Kind::Trash, Kind::Archive];

    /// The folder's name at the owner (the stack's names).
    pub fn folder(self) -> &'static str {
        match self {
            Kind::Inbox => "INBOX",
            Kind::Sent => "Sent",
            Kind::Drafts => "Drafts",
            Kind::Junk => "Junk",
            Kind::Trash => "Trash",
            Kind::Archive => "Archive",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Inbox => "inbox",
            Kind::Sent => "sent",
            Kind::Drafts => "drafts",
            Kind::Junk => "junk",
            Kind::Trash => "trash",
            Kind::Archive => "archive",
        }
    }

}

impl SharedRoot {
    /// `shared/<owner>`: the mailbox's Inbox, and the parent of its folders.
    pub fn prefix(&self) -> String {
        format!("{PREFIX}{}", self.owner)
    }

    /// Whether `folder` (a member's name for it) is in this mailbox.
    pub fn contains(&self, folder: &str) -> bool {
        owner_segment(folder) == Some(self.owner.as_str())
    }

    /// A member's name for a special folder.
    pub fn special(&self, kind: Kind) -> String {
        match kind {
            Kind::Inbox => self.prefix(),
            k => format!("{}/{}", self.prefix(), k.folder()),
        }
    }

    /// The kind of one of the mailbox's folders, when it is a special one.
    pub fn kind_of(&self, folder: &str) -> Option<Kind> {
        let p = self.prefix();
        if folder == p {
            return Some(Kind::Inbox);
        }
        let leaf = folder.strip_prefix(&p)?.strip_prefix('/')?;
        Kind::SPECIAL.into_iter().find(|k| k.folder() == leaf)
    }

    /// The owner's name for a member's folder name (`shared/x` is INBOX).
    pub fn owner_folder(&self, folder: &str) -> Option<String> {
        let p = self.prefix();
        if folder == p {
            return Some("INBOX".into());
        }
        folder.strip_prefix(&p)?.strip_prefix('/').filter(|r| !r.is_empty()).map(str::to_string)
    }

}

/// The owner part of a folder name in the namespace, if it is one:
/// `shared/<owner>` or `shared/<owner>/...`.
pub fn owner_segment(folder: &str) -> Option<&str> {
    let rest = folder.strip_prefix(PREFIX)?;
    let owner = rest.split('/').next().unwrap_or("");
    (!owner.is_empty()).then_some(owner)
}

/// A known owner: the mailbox id, its name, and whether it is active (a
/// deleted one stays known, with no members, until its mail is purged).
#[derive(Debug, Clone)]
struct Owner {
    id: i64,
    name: String,
    active: bool,
}

/// Owner login → every mailbox not purged yet.
static OWNERS: LazyLock<RwLock<HashMap<String, Owner>>> = LazyLock::new(Default::default);

/// Whether the owners were read since the start. Until then no shared
/// folder is served (nothing tells a member from anyone else). Tests seed
/// the owners themselves.
static LOADED: AtomicBool = AtomicBool::new(cfg!(test));

/// Replace the known owners: (login, mailbox id, name, active). At start
/// and after a change.
pub fn set_owners(owners: impl IntoIterator<Item = (String, i64, String, bool)>) {
    let map = owners.into_iter().map(|(login, id, name, active)| (login, Owner { id, name, active })).collect();
    *OWNERS.write().unwrap_or_else(|e| e.into_inner()) = map;
    LOADED.store(true, Ordering::Release);
}

/// Add or change one active owner (tests, and a new mailbox before the next refresh).
pub fn note_owner(login: &str, id: i64, name: &str) {
    OWNERS.write().unwrap_or_else(|e| e.into_inner()).insert(login.to_string(), Owner { id, name: name.to_string(), active: true });
}

/// One mailbox as the database has it: the owner, and its members (none
/// for a deleted mailbox).
pub fn put_owner(login: &str, id: i64, name: &str, active: bool, members: impl IntoIterator<Item = (String, Role)>) {
    OWNERS.write().unwrap_or_else(|e| e.into_inner()).insert(login.to_string(), Owner { id, name: name.to_string(), active });
    let map = members.into_iter().map(|(l, r)| (l.to_lowercase(), r)).collect();
    MEMBERS.write().unwrap_or_else(|e| e.into_inner()).insert(login.to_string(), map);
}

/// A deleted mailbox: still known (its folders stay refused to everyone),
/// with no members, until [`forget_owner`] after the purge.
pub fn note_owner_deleted(login: &str) {
    if let Some(o) = OWNERS.write().unwrap_or_else(|e| e.into_inner()).get_mut(login) {
        o.active = false;
    }
    MEMBERS.write().unwrap_or_else(|e| e.into_inner()).remove(login);
}

/// A purged mailbox: nothing of it is left on the mail server.
pub fn forget_owner(login: &str) {
    OWNERS.write().unwrap_or_else(|e| e.into_inner()).remove(login);
    MEMBERS.write().unwrap_or_else(|e| e.into_inner()).remove(login);
}

/// Owner login → the members (logins) Rave serves its folders to, with
/// their role. A member being removed is not one any more, even while
/// Dovecot still lets them in.
static MEMBERS: LazyLock<RwLock<HashMap<String, HashMap<String, Role>>>> = LazyLock::new(Default::default);

/// Replace the known members: (owner, member, role).
pub fn set_members(members: impl IntoIterator<Item = (String, String, Role)>) {
    let mut map: HashMap<String, HashMap<String, Role>> = HashMap::new();
    for (owner, login, role) in members {
        map.entry(owner).or_default().insert(login.to_lowercase(), role);
    }
    *MEMBERS.write().unwrap_or_else(|e| e.into_inner()) = map;
}

/// One member added or changed (`Some(role)`), or gone (`None`).
pub fn note_member(owner: &str, login: &str, role: Option<Role>) {
    let mut members = MEMBERS.write().unwrap_or_else(|e| e.into_inner());
    let map = members.entry(owner.to_string()).or_default();
    match role {
        Some(role) => map.insert(login.to_lowercase(), role),
        None => map.remove(&login.to_lowercase()),
    };
}

/// `login`'s role in the mailbox `folder` is in: `Ok(None)` for a folder
/// outside the shared mailboxes Rave manages, `Err(())` for one of a
/// mailbox `login` is not a member of (or a deleted one), and for every
/// shared folder while the owners are not read yet.
pub fn role_in(login: &str, folder: &str) -> Result<Option<Role>, ()> {
    role_when(LOADED.load(Ordering::Acquire), login, folder)
}

fn role_when(loaded: bool, login: &str, folder: &str) -> Result<Option<Role>, ()> {
    let Some(segment) = owner_segment(folder) else { return Ok(None) };
    if !loaded {
        return Err(());
    }
    // Owner logins are lower case, and the mail server lower-cases the name
    // it is given: `shared/Team@…` opens the same mailbox. Only the one
    // spelling Rave uses is served; every other one is refused.
    let owner = segment.to_lowercase();
    if !OWNERS.read().unwrap_or_else(|e| e.into_inner()).contains_key(&owner) {
        return Ok(None);
    }
    if segment != owner {
        return Err(());
    }
    let members = MEMBERS.read().unwrap_or_else(|e| e.into_inner());
    members.get(&owner).and_then(|m| m.get(&login.to_lowercase())).copied().map(Some).ok_or(())
}

/// Whether Rave serves `folder` to `login`: any folder outside the shared
/// mailboxes it manages (the mail server decides on those), and those of a
/// mailbox `login` is a member of.
pub fn may_open(login: &str, folder: &str) -> bool {
    role_in(login, folder).is_ok()
}

/// Whether `login` may change `folder` (move, delete, flag, file into it):
/// any folder outside the shared mailboxes, and those of a mailbox they
/// may send as. Marking read is not a change: every member may.
pub fn may_change(login: &str, folder: &str) -> bool {
    match role_in(login, folder) {
        Ok(None) => true,
        Ok(Some(role)) => role.may_send(),
        Err(()) => false,
    }
}

/// The shared mailbox `folder` is in, when it is in one Rave manages.
/// Folders another mail server shares (a namespace of its own) are `None`
/// and stay what they were.
/// Any spelling of a known owner counts (see [`role_in`]); the root is the
/// one Rave uses.
pub fn root_of(folder: &str) -> Option<SharedRoot> {
    let owner = owner_segment(folder)?.to_lowercase();
    let owners = OWNERS.read().unwrap_or_else(|e| e.into_inner());
    let o = owners.get(&owner)?;
    Some(SharedRoot { mailbox_id: o.id, owner, name: o.name.clone() })
}

/// The root of active mailbox `id`, when Rave knows it.
pub fn root_by_id(id: i64) -> Option<SharedRoot> {
    let owners = OWNERS.read().unwrap_or_else(|e| e.into_inner());
    owners
        .iter()
        .find(|(_, o)| o.id == id && o.active)
        .map(|(owner, o)| SharedRoot { mailbox_id: o.id, owner: owner.clone(), name: o.name.clone() })
}

/// Whether `folder` is in a shared mailbox Rave manages: personal features
/// (snooze, follow-up, mute, auto-empty, vacation, filter suggestions, the
/// badge) leave it alone.
pub fn is_shared(folder: &str) -> bool {
    root_of(folder).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> SharedRoot {
        SharedRoot { mailbox_id: 7, owner: "names-team@example.com".into(), name: "Team".into() }
    }

    #[test]
    fn folders_of_a_root() {
        let r = root();
        assert_eq!(r.prefix(), "shared/names-team@example.com");
        assert_eq!(r.special(Kind::Inbox), "shared/names-team@example.com");
        assert_eq!(r.special(Kind::Sent), "shared/names-team@example.com/Sent");
        assert_eq!(r.kind_of("shared/names-team@example.com"), Some(Kind::Inbox));
        assert_eq!(r.kind_of("shared/names-team@example.com/Trash"), Some(Kind::Trash));
        assert_eq!(r.kind_of("shared/names-team@example.com/Trash/Old"), None);
        assert_eq!(r.kind_of("shared/names-team@example.com.evil/Trash"), None);
        assert_eq!(r.owner_folder("shared/names-team@example.com").as_deref(), Some("INBOX"));
        assert_eq!(r.owner_folder("shared/names-team@example.com/A/B").as_deref(), Some("A/B"));
        assert_eq!(r.owner_folder("shared/names-team@example.com/"), None);
        assert_eq!(r.owner_folder("shared/names-team@example.comx/A"), None);
        assert!(r.contains("shared/names-team@example.com/Sent"));
        assert!(!r.contains("shared/names-team@example.co/Sent"));
        assert!(!r.contains("INBOX"));
    }

    #[test]
    fn owner_segments() {
        assert_eq!(owner_segment("shared/a@example.com"), Some("a@example.com"));
        assert_eq!(owner_segment("shared/a@example.com/Sent/x"), Some("a@example.com"));
        assert_eq!(owner_segment("shared/"), None);
        assert_eq!(owner_segment("shared"), None);
        assert_eq!(owner_segment("Shared/a@example.com"), None);
        assert_eq!(owner_segment("INBOX/shared/a@example.com"), None);
    }

    #[test]
    fn only_members_open_a_mailbox() {
        note_owner("names-open@example.com", 4, "Open");
        note_member("names-open@example.com", "Alice@example.com", Some(Role::Send));
        assert!(may_open("alice@example.com", "shared/names-open@example.com/Sent"));
        assert!(may_open("ALICE@example.com", "shared/names-open@example.com"));
        assert!(!may_open("bob@example.com", "shared/names-open@example.com"));
        // Personal folders, and shared ones Rave does not manage, are the mail server's call.
        assert!(may_open("bob@example.com", "INBOX"));
        assert!(may_open("bob@example.com", "shared/names-elsewhere@example.com/INBOX"));
        assert!(may_change("alice@example.com", "shared/names-open@example.com/Sent"));
        note_member("names-open@example.com", "alice@example.com", Some(Role::Read));
        assert!(may_open("alice@example.com", "shared/names-open@example.com/Sent"));
        assert!(!may_change("alice@example.com", "shared/names-open@example.com/Sent"));
        assert!(!may_change("bob@example.com", "shared/names-open@example.com"));
        assert!(may_change("bob@example.com", "INBOX"));
        note_member("names-open@example.com", "alice@example.com", None);
        assert!(!may_open("alice@example.com", "shared/names-open@example.com/Sent"));
        forget_owner("names-open@example.com");
        assert!(may_open("alice@example.com", "shared/names-open@example.com/Sent"));
    }

    #[test]
    fn another_spelling_of_an_owner_is_refused() {
        note_owner("names-case@example.com", 8, "Case");
        note_member("names-case@example.com", "alice@example.com", Some(Role::Send));
        assert!(may_open("alice@example.com", "shared/names-case@example.com"));
        for f in ["shared/Names-Case@example.com", "shared/NAMES-CASE@EXAMPLE.COM/Sent"] {
            assert!(!may_open("alice@example.com", f), "{f}");
            assert!(!may_change("alice@example.com", f), "{f}");
            assert!(is_shared(f), "personal features and agents leave {f} alone");
            assert_eq!(root_of(f).map(|r| r.owner).as_deref(), Some("names-case@example.com"));
        }
        assert!(!may_open("bob@example.com", "shared/Names-Case@example.com"));
        forget_owner("names-case@example.com");
    }

    #[test]
    fn a_deleted_mailbox_is_refused_until_purged() {
        note_owner("names-gone@example.com", 6, "Gone");
        note_member("names-gone@example.com", "alice@example.com", Some(Role::Send));
        note_owner_deleted("names-gone@example.com");
        assert!(!may_open("alice@example.com", "shared/names-gone@example.com"));
        assert!(is_shared("shared/names-gone@example.com/Sent"), "personal features still leave it alone");
        assert!(root_by_id(6).is_none(), "nothing is sent as it");
        forget_owner("names-gone@example.com");
    }

    #[test]
    fn nothing_shared_is_served_before_the_owners_are_read() {
        assert_eq!(role_when(false, "alice@example.com", "shared/names-any@example.com/Sent"), Err(()));
        assert_eq!(role_when(false, "alice@example.com", "INBOX"), Ok(None));
        assert_eq!(role_when(true, "alice@example.com", "shared/names-any@example.com/Sent"), Ok(None));
    }

    #[test]
    fn only_known_owners_are_roots() {
        note_owner("names-known@example.com", 3, "Known");
        assert_eq!(root_of("shared/names-known@example.com/Sent").map(|r| r.mailbox_id), Some(3));
        assert!(is_shared("shared/names-known@example.com"));
        // Another server's shared namespace, or an owner Rave does not manage.
        assert!(root_of("shared/names-other@example.com/Sent").is_none());
        assert!(root_of("Shared Folders/x").is_none());
        forget_owner("names-known@example.com");
        assert!(!is_shared("shared/names-known@example.com"));
    }
}
