//! Shared mailboxes against the doveadm mock and a user directory helper:
//! members get and lose their rights in the right order, a removed member's
//! copy goes, and sending as the mailbox is decided at send time.

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::error::{AppError, codes};
use crate::users::doveadm::mock::{KEY, MockState, MockUser, Shared, serve};
use crate::users::shutdown::tests::{Env, env};

const ANNA: &str = "anna@example.com";
const BOB: &str = "bob@example.com";

/// A user directory helper with `users` (list, add, delete).
fn directory_helper(dir: &std::path::Path, users: &[&str]) -> String {
    let file = dir.join("users");
    std::fs::write(&file, users.iter().map(|u| format!("{u}\n")).collect::<String>()).unwrap();
    let helper = dir.join("user-directory.sh");
    std::fs::write(
        &helper,
        format!(
            r#"#!/bin/sh
in=$(cat)
f='{f}'
u=$(printf '%s' "$in" | sed -n 's/.*"username":"\([^"]*\)".*/\1/p')
case "$in" in
  *'"op":"list"'*)
    printf '{{"users":['
    sep=''
    while read -r x; do printf '%s{{"username":"%s"}}' "$sep" "$x"; sep=','; done < "$f"
    printf ']}}\n'
    ;;
  *'"op":"add"'*)
    if grep -qx "$u" "$f"; then exit 4; fi
    echo "$u" >> "$f"
    ;;
  *'"op":"delete"'*)
    grep -vx "$u" "$f" > "$f.new"; mv "$f.new" "$f"
    ;;
esac
exit 0
"#,
            f = file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    helper.to_string_lossy().into_owned()
}

struct Setup {
    env: Env,
    ctx: Ctx,
    dovecot: Shared,
    _dir: tempfile::TempDir,
}

/// Anna and Bob with data, the directory, and Dovecot knowing `owner`.
async fn setup(owner: &str) -> Setup {
    let env = env();
    let dir = tempfile::tempdir().unwrap();
    let helper = directory_helper(dir.path(), &[ANNA, BOB]);
    let mut state = MockState::default();
    state.users.insert(owner.to_string(), MockUser::default());
    let (url, dovecot) = serve(state).await;
    let config: AppConfig = figment::Figment::new()
        .merge(("data_dir", env.ctx.data_dir.clone()))
        .merge(("user_directory_command", helper))
        .extract()
        .unwrap();
    let ctx = Ctx { config: Arc::new(config), users: env.ctx.clone(), doveadm: Some(Doveadm::with_key(&url, KEY)) };
    Setup { env, ctx, dovecot, _dir: dir }
}

fn acl(dovecot: &Shared, owner: &str, folder: &str, who: &str) -> Option<Vec<String>> {
    dovecot.lock().unwrap().users[owner].acl.get(&(folder.to_string(), format!("user={who}"))).cloned()
}

async fn members(s: &Setup, id: i64) -> Vec<store::Member> {
    on(&s.env.ctx.server_db, move |c| store::members(c, id)).await.unwrap()
}

async fn notified_folders(s: &Setup, hash: &str) -> Vec<String> {
    db::pool::with_user_db(&s.env.ctx.db_pool_manager, hash, db::notification_preferences::get_preferences)
        .await
        .unwrap()
        .folders
}

fn code(e: &AppError) -> &'static str {
    match e {
        AppError::Status { code, .. } | AppError::Coded { code, .. } => code,
        other => panic!("no code: {other:?}"),
    }
}

#[tokio::test]
async fn a_member_gets_rights_on_every_folder_and_loses_them_when_removed() {
    let owner = "tests-team@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Team").await.unwrap();
    assert_eq!(root_of(&format!("shared/{owner}/Sent")).map(|r| r.mailbox_id), Some(mailbox.id));

    set_member(&s.ctx, ANNA, mailbox.id, ANNA, Role::Send).await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Read).await.unwrap();
    // Send: all but the right to give rights; read: read and mark read.
    let anna = acl(&s.dovecot, owner, "INBOX", ANNA).unwrap();
    assert!(anna.iter().any(|r| r == "insert") && anna.iter().any(|r| r == "post") && !anna.iter().any(|r| r == "admin"));
    assert_eq!(acl(&s.dovecot, owner, "Sent", BOB).unwrap(), ["lookup", "read", "write-seen"]);
    assert!(names::may_open(BOB, &format!("shared/{owner}")));
    // New members hear of new mail in the shared Inbox (push on).
    assert!(notified_folders(&s, &s.env.bob).await.contains(&format!("shared/{owner}")));

    remove_member(&s.ctx, mailbox.id, BOB).await.unwrap();
    assert_eq!(acl(&s.dovecot, owner, "INBOX", BOB), None);
    assert_eq!(acl(&s.dovecot, owner, "Sent", BOB), None);
    assert!(acl(&s.dovecot, owner, "INBOX", ANNA).is_some(), "the others keep theirs");
    assert!(!names::may_open(BOB, &format!("shared/{owner}")));
    assert_eq!(members(&s, mailbox.id).await.iter().map(|m| m.login.as_str()).collect::<Vec<_>>(), [ANNA]);
    assert!(!notified_folders(&s, &s.env.bob).await.iter().any(|f| f.starts_with("shared/")));
}

#[tokio::test]
async fn members_must_be_users_and_not_the_mailbox() {
    let owner = "tests-who@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Who").await.unwrap();
    for login in ["carol@example.com", owner, "not a login"] {
        assert!(
            matches!(set_member(&s.ctx, ANNA, mailbox.id, login, Role::Read).await, Err(SharedError::InvalidMember(_))),
            "{login}"
        );
    }
    // The address is taken now.
    assert!(matches!(create(&s.ctx, ANNA, owner, "Again").await, Err(SharedError::Exists)));
}

#[tokio::test]
async fn a_removal_while_the_mail_server_is_down_is_finished_by_the_next_pass() {
    let owner = "tests-down@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Down").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Send).await.unwrap();

    s.dovecot.lock().unwrap().down = true;
    remove_member(&s.ctx, mailbox.id, BOB).await.unwrap();
    // Rave refuses at once; Dovecot still has the rights; the row waits.
    assert!(!names::may_open(BOB, &format!("shared/{owner}/Sent")));
    assert!(acl(&s.dovecot, owner, "INBOX", BOB).is_some());
    assert!(members(&s, mailbox.id).await.iter().any(|m| m.login == BOB && m.revoking));
    let err = send_credentials(&s.env.ctx.server_db, &s.env.ctx.db_pool_manager, &s.ctx.config, mailbox.id, BOB, owner)
        .await
        .unwrap_err();
    assert_eq!(code(&err), codes::SHARED_MAILBOX_NOT_MEMBER);

    s.dovecot.lock().unwrap().down = false;
    reconcile_all(&s.ctx).await;
    assert_eq!(acl(&s.dovecot, owner, "INBOX", BOB), None);
    assert!(members(&s, mailbox.id).await.is_empty());
}

#[tokio::test]
async fn only_a_member_who_may_send_sends_and_only_through_the_mailbox() {
    let owner = "tests-send@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Send").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, ANNA, Role::Send).await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Read).await.unwrap();
    let (server, pools, config) = (&s.env.ctx.server_db, &s.env.ctx.db_pool_manager, &s.ctx.config);

    let not_member = send_credentials(server, pools, config, mailbox.id, "carol@example.com", owner).await.unwrap_err();
    assert_eq!(code(&not_member), codes::SHARED_MAILBOX_NOT_MEMBER);
    let read_only = send_credentials(server, pools, config, mailbox.id, BOB, owner).await.unwrap_err();
    assert_eq!(code(&read_only), codes::SHARED_MAILBOX_READ_ONLY);
    // A sender, but the mailbox has no account that sends as the address.
    let no_account = send_credentials(server, pools, config, mailbox.id, ANNA, owner).await.unwrap_err();
    assert_eq!(code(&no_account), codes::SHARED_MAILBOX_NO_SEND_ACCOUNT);

    // Removed after a send was scheduled: refused when it is due.
    remove_member(&s.ctx, mailbox.id, ANNA).await.unwrap();
    let removed = send_credentials(server, pools, config, mailbox.id, ANNA, owner).await.unwrap_err();
    assert_eq!(code(&removed), codes::SHARED_MAILBOX_NOT_MEMBER);
}

#[tokio::test]
async fn a_removed_members_copy_of_the_mailbox_goes() {
    let owner = "tests-copy@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Copy").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Send).await.unwrap();
    let (inbox, sent, id) = (format!("shared/{owner}"), format!("shared/{owner}/Sent"), mailbox.id);
    db::pool::with_user_db(&s.env.ctx.db_pool_manager, &s.env.bob, move |c| {
        db::folders::insert_folder_if_new(c, "INBOX", Some("/"), "")?;
        db::folders::insert_folder_if_new(c, &inbox, Some("/"), "")?;
        db::folders::insert_folder_if_new(c, &sent, Some("/"), "")?;
        db::identities::ensure_shared_identity(c, id, "team@example.com", "Team").map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .unwrap();

    remove_member(&s.ctx, mailbox.id, BOB).await.unwrap();
    let (folders, identities) = db::pool::with_user_db(&s.env.ctx.db_pool_manager, &s.env.bob, |c| {
        Ok((db::folders::get_all_folders(c)?, db::identities::list_identities(c)?))
    })
    .await
    .unwrap();
    assert_eq!(folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["INBOX"]);
    assert!(identities.iter().all(|i| i.shared_mailbox_id.is_none()));
}

#[tokio::test]
async fn a_purged_member_loses_their_rights_first() {
    let owner = "tests-purge@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Purge").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Read).await.unwrap();
    on_purge(&s.env.ctx.server_db, s.ctx.doveadm.as_ref().unwrap(), BOB).await.unwrap();
    assert_eq!(acl(&s.dovecot, owner, "INBOX", BOB), None);
    assert!(members(&s, mailbox.id).await.is_empty());

    // The mailbox purged as a user: its row goes too.
    after_purge(&s.env.ctx.server_db, owner).await.unwrap();
    let id = mailbox.id;
    assert!(on(&s.env.ctx.server_db, move |c| store::get(c, id)).await.unwrap().is_none());
    assert!(root_of(&format!("shared/{owner}")).is_none());
}

#[test]
fn owner_logins_are_plain_addresses() {
    assert_eq!(clean_owner_login(" Team@Example.com ").as_deref(), Some("team@example.com"));
    for bad in ["team", "te am@example.com", "a/b@example.com", "../x@example.com", "50%@example.com", ""] {
        assert_eq!(clean_owner_login(bad), None, "{bad}");
    }
}

#[test]
fn the_owners_password_is_sealed_to_its_login() {
    let sealed = sealer().unwrap().seal(&aad("tests-seal@example.com"), b"secret");
    let mailbox = SharedMailbox {
        id: 1,
        login: "tests-seal@example.com".into(),
        user_hash: String::new(),
        name: "Seal".into(),
        password_enc: sealed,
        created_at: 0,
        created_by: String::new(),
        disabled_at: None,
    };
    assert_eq!(owner_password(&mailbox).as_deref(), Some("secret"));
    let moved = SharedMailbox { login: "tests-other@example.com".into(), ..mailbox };
    assert_eq!(owner_password(&moved), None, "not usable for another login");
}

#[tokio::test]
async fn the_mailboxs_own_login_is_kept_for_its_accounts_but_not_once_deleted() {
    let owner = "tests-login@example.com";
    let s = setup(owner).await;
    assert!(owner_logins(&s.ctx).await.is_empty(), "no mailbox yet");
    let mailbox = create(&s.ctx, ANNA, owner, "Login").await.unwrap();
    // Without an IMAP server configured there is nothing to log in to.
    assert!(owner_logins(&s.ctx).await.is_empty());

    let mut config = (*s.ctx.config).clone();
    config.imap_host = Some("imap.example.com".into());
    let ctx = Ctx { config: Arc::new(config), ..s.ctx.clone() };
    let logins = owner_logins(&ctx).await;
    assert_eq!(logins.len(), 1);
    let (hash, creds) = &logins[0];
    assert_eq!(hash, &mailbox.user_hash);
    assert_eq!(creds.email, owner);
    assert_eq!(Some(creds.password.clone()), owner_password(&mailbox));

    let id = mailbox.id;
    on(&s.env.ctx.server_db, move |c| store::disable(c, id, 1)).await.unwrap();
    assert!(owner_logins(&ctx).await.is_empty());
}

#[tokio::test]
async fn fewer_rights_close_the_members_open_connections() {
    let owner = "tests-kick@example.com";
    let s = setup(owner).await;
    s.dovecot.lock().unwrap().users.insert(BOB.to_string(), MockUser::default());
    let kicked = |s: &Setup| s.dovecot.lock().unwrap().users[BOB].kicked;
    let mailbox = create(&s.ctx, ANNA, owner, "Kick").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Send).await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Send).await.unwrap();
    assert_eq!(kicked(&s), 0, "more or the same rights keep them");
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Read).await.unwrap();
    assert_eq!(kicked(&s), 1, "send → read");
    remove_member(&s.ctx, mailbox.id, BOB).await.unwrap();
    assert_eq!(kicked(&s), 2, "removed");
    // After the rights changed, not before.
    let commands = s.dovecot.lock().unwrap().commands.clone();
    let last_kick = commands.iter().rposition(|c| c == "kick").unwrap();
    let last_acl = commands.iter().rposition(|c| c == "aclDelete").unwrap();
    assert!(last_acl < last_kick, "{commands:?}");
}

#[tokio::test]
async fn a_demotion_while_the_mail_server_is_down_counts_at_once() {
    let owner = "tests-demote@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Demote").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Send).await.unwrap();
    let sent = format!("shared/{owner}/Sent");

    s.dovecot.lock().unwrap().down = true;
    assert!(set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Read).await.is_err());
    // Rave and the database say read; Dovecot catches up on the next pass.
    assert!(names::may_open(BOB, &sent) && !names::may_change(BOB, &sent));
    assert_eq!(members(&s, mailbox.id).await.iter().map(|m| m.role).collect::<Vec<_>>(), [Role::Read]);
    // A promotion that could not be set is not kept.
    set_member(&s.ctx, ANNA, mailbox.id, ANNA, Role::Read).await.unwrap_err();
    s.dovecot.lock().unwrap().down = false;
    set_member(&s.ctx, ANNA, mailbox.id, ANNA, Role::Read).await.unwrap();
    s.dovecot.lock().unwrap().down = true;
    assert!(set_member(&s.ctx, ANNA, mailbox.id, ANNA, Role::Send).await.is_err());
    assert!(!names::may_change(ANNA, &sent));
    assert_eq!(members(&s, mailbox.id).await.iter().find(|m| m.login == ANNA).map(|m| m.role), Some(Role::Read));

    s.dovecot.lock().unwrap().down = false;
    reconcile_all(&s.ctx).await;
    assert_eq!(acl(&s.dovecot, owner, "Sent", BOB).unwrap(), ["lookup", "read", "write-seen"]);
}

#[tokio::test]
async fn rights_that_could_not_be_read_are_not_taken_for_none() {
    let owner = "tests-aclget@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "AclGet").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Read).await.unwrap();
    s.dovecot.lock().unwrap().users.get_mut(owner).unwrap().acl_fails = true;
    remove_member(&s.ctx, mailbox.id, BOB).await.unwrap();
    assert!(acl(&s.dovecot, owner, "INBOX", BOB).is_some());
    assert!(members(&s, mailbox.id).await.iter().any(|m| m.login == BOB && m.revoking), "the removal waits");
    assert!(reconcile_mailbox(&s.ctx, &mailbox).await.is_err());

    s.dovecot.lock().unwrap().users.get_mut(owner).unwrap().acl_fails = false;
    reconcile_all(&s.ctx).await;
    assert_eq!(acl(&s.dovecot, owner, "INBOX", BOB), None);
    assert!(members(&s, mailbox.id).await.is_empty());
}

#[tokio::test]
async fn a_deleted_mailbox_stays_refused_until_it_is_purged() {
    let owner = "tests-deleted@example.com";
    let s = setup(owner).await;
    let mailbox = create(&s.ctx, ANNA, owner, "Deleted").await.unwrap();
    set_member(&s.ctx, ANNA, mailbox.id, BOB, Role::Send).await.unwrap();
    let id = mailbox.id;
    on(&s.env.ctx.server_db, move |c| store::disable(c, id, 1)).await.unwrap();
    names::note_owner_deleted(owner);
    // The hourly pass keeps it known, with nobody in it.
    reconcile_all(&s.ctx).await;
    assert!(!names::may_open(BOB, &format!("shared/{owner}")));
    assert!(is_shared(&format!("shared/{owner}/Sent")));
    assert_eq!(acl(&s.dovecot, owner, "INBOX", BOB), None);

    after_purge(&s.env.ctx.server_db, owner).await.unwrap();
    assert!(!is_shared(&format!("shared/{owner}")));
}
