//! The rights a role gives on each folder, and the changes that bring a
//! mailbox's folders to what `shared_members` says (`reconcile`).
//!
//! Identifiers are always `user=<login>`, never `anyone` or
//! `authenticated`, and nobody gets `admin` (a member cannot pass rights
//! on). Rights are set on every folder of the mailbox: a folder made later
//! (a member's subfolder copies its parent's rights, a top-level one made
//! by a filter or the owner's import gets none) is covered by the next
//! reconcile pass.

use std::collections::{BTreeMap, BTreeSet};

use crate::db::shared_mailboxes::{Member, Role};
use crate::users::doveadm::AclChange;

use super::names::Kind;

const READ: [&str; 3] = ["lookup", "read", "write-seen"];
const SEND: [&str; 9] = ["lookup", "read", "write-seen", "write", "insert", "post", "expunge", "create", "write-deleted"];

/// Whether the owner's folder is one that must stay (INBOX and the special ones).
fn is_fixed(owner_folder: &str) -> bool {
    owner_folder == "INBOX" || Kind::SPECIAL.iter().any(|k| k.folder() == owner_folder)
}

/// The rights (doveadm names) `role` gives on the owner's `folder`.
pub fn rights(role: Role, owner_folder: &str) -> Vec<&'static str> {
    match role {
        Role::Read => READ.to_vec(),
        Role::Send => {
            let mut r = SEND.to_vec();
            // Removing a folder: not INBOX and the special ones.
            if !is_fixed(owner_folder) {
                r.push("delete");
            }
            r
        }
    }
}

pub fn identifier(login: &str) -> String {
    format!("user={login}")
}

/// What to change so that every folder has exactly the members' rights:
/// `current` is each folder's rights now (from `aclGet`). Rights of users
/// who are no active member (removed, revoking, or never Rave's) go.
pub fn reconcile(folders: &[String], current: &[Vec<(String, Vec<String>)>], members: &[Member]) -> Vec<AclChange> {
    let active: BTreeMap<String, Role> =
        members.iter().filter(|m| !m.revoking).map(|m| (identifier(&m.login), m.role)).collect();
    let mut changes = Vec::new();
    for (i, folder) in folders.iter().enumerate() {
        let now: BTreeMap<&str, BTreeSet<&str>> = current
            .get(i)
            .into_iter()
            .flatten()
            .map(|(id, r)| (id.as_str(), r.iter().map(String::as_str).collect()))
            .collect();
        for (id, role) in &active {
            let want = rights(*role, folder);
            let want_set: BTreeSet<&str> = want.iter().copied().collect();
            if now.get(id.as_str()) != Some(&want_set) {
                changes.push(AclChange::Set { mailbox: folder.clone(), id: id.clone(), rights: want });
            }
        }
        for id in now.keys() {
            // Only user rights are Rave's; anything else (an administrator's
            // own `owner` entry) is left as it is.
            if id.starts_with("user=") && !active.contains_key(*id) {
                changes.push(AclChange::Delete { mailbox: folder.clone(), id: id.to_string() });
            }
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(login: &str, role: Role, revoking: bool) -> Member {
        Member { mailbox_id: 1, login: login.into(), role, revoking, added_at: 0, added_by: "a".into() }
    }

    #[test]
    fn rights_per_role() {
        assert_eq!(rights(Role::Read, "INBOX"), ["lookup", "read", "write-seen"]);
        let send = rights(Role::Send, "Sent");
        assert!(send.contains(&"insert") && send.contains(&"expunge") && !send.contains(&"delete"));
        assert!(rights(Role::Send, "Projects").contains(&"delete"));
        assert!(!rights(Role::Send, "INBOX").contains(&"delete"));
        for role in [Role::Read, Role::Send] {
            assert!(!rights(role, "Projects").contains(&"admin"), "nobody may pass rights on");
        }
    }

    #[test]
    fn reconcile_sets_missing_and_removes_strangers() {
        let folders = vec!["INBOX".to_string(), "Projects".to_string()];
        let current = vec![
            vec![
                ("user=alice@example.com".to_string(), rights(Role::Send, "INBOX").iter().map(|s| s.to_string()).collect()),
                ("user=mallory@example.com".to_string(), vec!["lookup".to_string(), "read".to_string()]),
                ("owner".to_string(), vec!["lookup".to_string()]),
            ],
            vec![],
        ];
        let members = vec![
            member("alice@example.com", Role::Send, false),
            member("bob@example.com", Role::Read, false),
            member("carol@example.com", Role::Read, true),
        ];
        let changes = reconcile(&folders, &current, &members);
        // INBOX: alice already right; bob set; mallory removed; owner untouched.
        assert!(changes.contains(&AclChange::Set { mailbox: "INBOX".into(), id: "user=bob@example.com".into(), rights: rights(Role::Read, "INBOX") }));
        assert!(changes.contains(&AclChange::Delete { mailbox: "INBOX".into(), id: "user=mallory@example.com".into() }));
        assert!(!changes.iter().any(|c| matches!(c, AclChange::Set { mailbox, id, .. } if mailbox == "INBOX" && id == "user=alice@example.com")));
        assert!(!changes.iter().any(|c| matches!(c, AclChange::Delete { id, .. } if id == "owner")));
        // Projects: both members set; the revoking one nowhere.
        assert_eq!(changes.iter().filter(|c| matches!(c, AclChange::Set { mailbox, .. } if mailbox == "Projects")).count(), 2);
        assert!(!changes.iter().any(|c| matches!(c, AclChange::Set { id, .. } if id.contains("carol"))));
        // Applying them leaves nothing to do.
        let after: Vec<Vec<(String, Vec<String>)>> = folders
            .iter()
            .map(|f| {
                members
                    .iter()
                    .filter(|m| !m.revoking)
                    .map(|m| (identifier(&m.login), rights(m.role, f).iter().map(|s| s.to_string()).collect()))
                    .collect()
            })
            .collect();
        assert!(reconcile(&folders, &after, &members).is_empty());
    }
}
