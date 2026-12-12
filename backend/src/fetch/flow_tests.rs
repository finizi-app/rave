//! Fetching, delivery, cleanup and spam report-back against the in-memory
//! remote server (`fake.rs`) and the mock local IMAP client.

use std::sync::Arc;
use std::time::Duration;

use super::cycle::run_account;
use super::fake::{service, service_with, FakeRemote};
use super::*;
use crate::db::fetch_accounts::{self as fa, AccountFields};
use crate::db::folders::UpsertFolderParams;
use crate::db::messages::UpsertMessageParams;
use crate::imap::client::mock::MockImapClient;

const USER: &str = "ab12cd";

struct Env {
    _tmp: tempfile::TempDir,
    db: Arc<db::pool::DbPoolManager>,
}

fn env() -> Env {
    // These tests cover the legacy cleanup/spam code paths; production runs read-only.
    crate::fetch::set_read_only(false);
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_str().unwrap().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let db = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    Env { _tmp: tmp, db }
}

fn local_creds() -> ImapCredentials {
    ImapCredentials { host: "mail.here".into(), port: 993, tls: true, email: "anna@here".into(), password: "pw".into() }
}

fn fields(fetch_spam: bool, backfill: Option<u32>) -> AccountFields {
    AccountFields {
        name: "Gmail".into(),
        host: "imap.example.com".into(),
        port: 993,
        security: "tls".into(),
        username: "anna@gmail.example".into(),
        auth: "password".into(),
        fetch_spam,
        enabled: true,
        apply_filters: true,
        cleanup_days: None,
        backfill_days: backfill,
        local_login: "anna@here".into(),
        deliver_folder: None,
    }
}

async fn add_account(svc: &FetchService, f: AccountFields) -> fa::FetchAccount {
    let seal = svc.sealer(USER);
    let created = now() - 3600;
    let id = db::pool::with_user_db(&svc.db, USER, move |c| fa::insert_account_sealed(c, &f, |id| seal(id, b"secret"), created)).await.unwrap();
    svc.load(USER, id).await.unwrap()
}

async fn ledger(svc: &FetchService) -> Vec<(String, String, String)> {
    db::pool::with_user_db(&svc.db, USER, |c| {
        let mut st = c.prepare("SELECT remote_folder, message_key, result FROM fetch_ledger ORDER BY id").unwrap();
        Ok(st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect())
    })
    .await
    .unwrap()
}

/// A message in Rave's cache of the mailbox here.
async fn cache(svc: &FetchService, folder: &'static str, uid: u32, message_id: &'static str) {
    db::pool::with_user_db(&svc.db, USER, move |c| {
        let flags = if folder == "Junk" { "\\Junk" } else { "" };
        let known: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM folders WHERE name = ?1)", [folder], |r| r.get(0)).unwrap();
        if !known {
            db::folders::upsert_folder(c, UpsertFolderParams { name: folder, delimiter: Some("/"), parent: None, flags_csv: flags, is_subscribed: true, total_count: 0, unread_count: 0, uid_validity: 1, highest_modseq: 0 })?;
        }
        db::messages::upsert_message(c, folder, uid, UpsertMessageParams { message_id: Some(message_id), in_reply_to: None, references_header: None, subject: "s", from_address: "a@b", from_name: "A", to_json: "[]", cc_json: "[]", date: "2026-01-01T00:00:00Z", date_epoch: 1, flags_csv: "", size: 10, has_attachments: false, snippet: "", reaction: None })
    })
    .await
    .unwrap();
}

/// The copy here of a remote message: same Message-ID, sender, Date and size.
async fn cache_copy(svc: &FetchService, remote: &FakeRemote, rfolder: &str, ruid: u32, folder: &'static str, uid: u32, message_id: &'static str) {
    let (from, date, size) = remote.copy_fields(rfolder, ruid);
    db::pool::with_user_db(&svc.db, USER, move |c| {
        let flags = match folder { "Junk" => "\\Junk", "Sent" => "\\Sent", _ => "" };
        let known: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM folders WHERE name = ?1)", [folder], |r| r.get(0)).unwrap();
        if !known {
            db::folders::upsert_folder(c, UpsertFolderParams { name: folder, delimiter: Some("/"), parent: None, flags_csv: flags, is_subscribed: true, total_count: 0, unread_count: 0, uid_validity: 1, highest_modseq: 0 })?;
        }
        db::messages::upsert_message(c, folder, uid, UpsertMessageParams { message_id: Some(message_id), in_reply_to: None, references_header: None, subject: "s", from_address: &from, from_name: "", to_json: "[]", cc_json: "[]", date: "", date_epoch: date, flags_csv: "", size, has_attachments: false, snippet: "", reaction: None })
    })
    .await
    .unwrap();
}

/// A ledger row as a fetch writes it, for a message at the source.
async fn ledger_row(svc: &FetchService, remote: &FakeRemote, account_id: i64, rfolder: &str, ruid: u32, key: &str, result: &str) {
    let entry = fa::LedgerEntry {
        account_id,
        remote_folder: "INBOX".into(),
        remote_uid: ruid,
        uid_validity: 1,
        message_key: key.into(),
        size: remote.copy_fields(rfolder, ruid).2,
        fetched_at: 0,
        result: result.into(),
    };
    db::pool::with_user_db(&svc.db, USER, move |c| fa::ledger_insert(c, &entry)).await.unwrap();
}

#[tokio::test]
async fn first_connection_fetches_only_new_mail_and_appends_with_internaldate() {
    let e = env();
    let remote = FakeRemote::new();
    remote.add("INBOX", Some("<old1@x>"), "Old", 3, &[]);
    remote.add("INBOX", Some("<old2@x>"), "Old", 1, &["\\Seen"]);
    let local = Arc::new(MockImapClient::new());
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;

    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!(r.fetched, 0, "mail already there is left alone");
    assert!(local.appended_dated.lock().unwrap().is_empty());

    remote.add("INBOX", Some("<new@x>"), "New", 0, &["\\Seen", "\\Deleted"]);
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!(r.fetched, 1);
    let appended = local.appended_dated.lock().unwrap().clone();
    assert_eq!(appended.len(), 1);
    let (folder, raw, flags, date) = &appended[0];
    assert_eq!(folder, "INBOX");
    assert!(raw.starts_with(b"X-Rave-Fetched-From: Gmail\r\nFrom: Sender"));
    assert_eq!(flags, &vec!["\\Seen".to_string()], "only \\Seen, \\Flagged and \\Answered carry over");
    let d = date.as_deref().unwrap();
    assert!(d.starts_with('"') && d.ends_with('"') && d.len() == 28, "INTERNALDATE kept: {d}");
    assert_eq!(ledger(&svc).await, vec![("INBOX".into(), "<new@x>".into(), "append".into())]);

    // Nothing new: nothing fetched again.
    assert_eq!(run_account(&svc, USER, &account).await.unwrap(), cycle::Report::default());
    // Status counts today's mail.
    assert_eq!(db::pool::with_user_db(&svc.db, USER, move |c| Ok(fa::fetched_since(c, account.id, 0))).await.unwrap(), 1);
}

#[tokio::test]
async fn ledger_dedups_by_message_id_and_hash_also_across_uidvalidity() {
    let e = env();
    let remote = FakeRemote::new();
    let local = Arc::new(MockImapClient::new());
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();

    remote.add("INBOX", Some("<a@x>"), "A", 0, &[]);
    remote.add("INBOX", None, "No id", 0, &[]);
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 2);
    // The same Message-ID again (a resend, or the copy a spam report brings back).
    remote.add("INBOX", Some("<a@x>"), "A again", 0, &[]);
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!((r.fetched, r.skipped), (0, 1));

    // The server renumbers the folder: nothing comes twice, new mail still comes.
    remote.renumber("INBOX");
    remote.add("INBOX", Some("<b@x>"), "B", 0, &[]);
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!(r.fetched, 1);
    assert!(r.skipped >= 2);
    let keys: Vec<String> = ledger(&svc).await.into_iter().map(|l| l.1).collect();
    assert_eq!(keys.len(), 3);
    assert!(keys.iter().any(|k| k.starts_with("hash:")));
    assert_eq!(local.appended_dated.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn backfill_skips_mail_already_here() {
    let e = env();
    let remote = FakeRemote::new();
    let here = remote.add("INBOX", Some("<here@x>"), "Already here", 2, &[]);
    remote.add("INBOX", Some("<elsewhere@x>"), "Only there", 2, &[]);
    let searched = remote.add("INBOX", Some("<searched@x>"), "Here, not cached", 2, &[]);
    remote.add("INBOX", Some("<ancient@x>"), "Too old", 30, &[]);
    // "Archive" is not fully cached: its Message-IDs are searched on the server,
    // and the found message's headers must match too.
    let (from, date, size) = remote.copy_fields("INBOX", searched);
    let header = crate::imap::client::ImapMessageHeader {
        uid: 1, subject: None, from: vec![crate::imap::client::EmailAddress { name: None, address: from }], to: vec![],
        date: None, date_epoch: date, flags: vec![], has_attachments: false, size, message_id: Some("<searched@x>".into()),
        in_reply_to: None, references: None, cc: vec![], reaction: None, fetched_from: None, delivered_to: vec![],
    };
    let local = Arc::new(MockImapClient::new().with_server_message_id("Archive", "<searched@x>").with_headers(vec![header]));
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    cache_copy(&svc, &remote, "INBOX", here, "INBOX", 1, "<here@x>").await;
    db::pool::with_user_db(&svc.db, USER, |c| db::folders::upsert_folder(c, UpsertFolderParams { name: "Archive", delimiter: Some("/"), parent: None, flags_csv: "", is_subscribed: true, total_count: 5, unread_count: 0, uid_validity: 1, highest_modseq: 0 })).await.unwrap();

    let account = add_account(&svc, fields(false, Some(7))).await;
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!((r.fetched, r.skipped), (1, 2));
    let appended = local.appended_dated.lock().unwrap().clone();
    assert!(String::from_utf8_lossy(&appended[0].1).contains("Only there"));
    let results: Vec<_> = ledger(&svc).await.into_iter().map(|l| (l.1, l.2)).collect();
    assert!(results.contains(&("<here@x>".into(), "local".into())));
    assert!(results.contains(&("<searched@x>".into(), "local".into())));
    // Done once: the request is cleared.
    assert!(svc.load(USER, account.id).await.unwrap().backfill_days.is_none());
}

#[tokio::test]
async fn backfill_skips_own_notices_filed_outside_sent_without_recording_them() {
    let e = env();
    let remote = FakeRemote::new();
    // A monitoring notice sent as the user, filed into "Homelab" here by a rule.
    let notice = remote.add_from("INBOX", "anna@gmail.example", "<notice@x>", "Disk full", 1);
    let local = Arc::new(MockImapClient::new());
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    cache_copy(&svc, &remote, "INBOX", notice, "Homelab", 1, "<notice@x>").await;

    let account = add_account(&svc, fields(false, Some(7))).await;
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!((r.fetched, r.skipped), (0, 1), "not delivered a second time");
    assert!(local.appended_dated.lock().unwrap().is_empty());
    // Not in the ledger: cleanup at the source decides on its own (Sent rule).
    assert!(ledger(&svc).await.iter().all(|l| l.1 != "<notice@x>"));
}

#[tokio::test]
async fn delivers_into_the_chosen_folder_creating_it_and_spam_still_to_junk() {
    let e = env();
    let remote = FakeRemote::gmail();
    let local = Arc::new(MockImapClient::new().with_missing_folder("Work"));
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    cache(&svc, "Junk", 1, "<unrelated@x>").await;
    let account = add_account(&svc, AccountFields { deliver_folder: Some("Work".into()), ..fields(true, None) }).await;
    run_account(&svc, USER, &account).await.unwrap();

    remote.add("INBOX", Some("<one@x>"), "One", 0, &[]);
    remote.add("INBOX", Some("<two@x>"), "Two", 0, &[]);
    remote.add("[Gmail]/Spam", Some("<spam@x>"), "Spam", 0, &[]);
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!(r.fetched, 3);
    assert_eq!(local.created_folders.lock().unwrap().clone(), vec!["Work".to_string()], "created once, when missing");
    let folders: Vec<String> = local.appended_dated.lock().unwrap().iter().map(|a| a.0.clone()).collect();
    assert_eq!(folders.iter().filter(|f| *f == "Work").count(), 2);
    assert_eq!(folders.iter().filter(|f| *f == "Junk").count(), 1, "spam still goes to Junk");
    assert!(!folders.contains(&"INBOX".to_string()));
}

#[tokio::test]
async fn with_lmtp_and_filters_sieve_decides_over_the_chosen_folder() {
    let e = env();
    let (port, mut rx) = lmtp::tests::fake_server("250 2.0.0 Saved\r\n").await;
    let remote = FakeRemote::gmail();
    let local = Arc::new(MockImapClient::new());
    let lmtp = LmtpTarget { host: "127.0.0.1".into(), port, recipient: "{login}".into() };
    let svc = service_with(Arc::clone(&e.db), remote.clone(), Some(lmtp), local.clone());
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, AccountFields { deliver_folder: Some("Work".into()), ..fields(false, None) }).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<one@x>"), "One", 0, &[]);
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 1);
    assert!(rx.recv().await.is_some(), "delivered over LMTP");
    assert!(local.appended_dated.lock().unwrap().is_empty());
}

/// MAIL_PROXY_LOGIN: the mail server hands the login on to another IMAP
/// server; LMTP would put the mail in the local mailbox nobody reads, so it
/// is stored with APPEND (through the proxy), filters or not.
#[tokio::test]
async fn the_proxied_login_is_stored_by_append_not_lmtp() {
    let e = env();
    let (port, mut rx) = lmtp::tests::fake_server("250 2.0.0 Saved\r\n").await;
    let remote = FakeRemote::gmail();
    let local = Arc::new(MockImapClient::new());
    let lmtp = LmtpTarget { host: "127.0.0.1".into(), port, recipient: "{login}".into() };
    let mut svc = service_with(Arc::clone(&e.db), remote.clone(), Some(lmtp), local.clone());
    svc.lmtp_skip = Some("anna@here".into());
    assert!(svc.lmtp_for(" Anna@Here ").is_none() && svc.lmtp_for("bob@here").is_some());
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(true, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<one@x>"), "One", 0, &[]);
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 1);
    assert_eq!(local.appended_dated.lock().unwrap().len(), 1, "stored by APPEND");
    assert!(rx.try_recv().is_err(), "nothing over LMTP");
    // The login is kept for it, as without LMTP.
    assert!(svc.needs_login(&e.db, USER).await);
}

#[tokio::test]
async fn delivers_over_lmtp_and_spam_by_append_to_junk() {
    let e = env();
    let (port, mut rx) = lmtp::tests::fake_server("250 2.0.0 Saved\r\n").await;
    let remote = FakeRemote::gmail();
    let local = Arc::new(MockImapClient::new());
    let lmtp = LmtpTarget { host: "127.0.0.1".into(), port, recipient: "{login}".into() };
    let svc = service_with(Arc::clone(&e.db), remote.clone(), Some(lmtp), local.clone());
    svc.note_session(USER, local_creds());
    cache(&svc, "Junk", 1, "<unrelated@x>").await;
    let account = add_account(&svc, fields(true, None)).await;
    run_account(&svc, USER, &account).await.unwrap();

    remote.add("INBOX", Some("<ham@x>"), "Ham", 0, &[]);
    remote.add("[Gmail]/Spam", Some("<spam@x>"), "Spam", 0, &[]);
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!(r.fetched, 2);
    let (commands, data) = rx.recv().await.unwrap();
    assert!(commands.contains(&"RCPT TO:<anna@here>".to_string()));
    assert!(data.starts_with(b"X-Rave-Fetched-From: Gmail\r\n"));
    let appended = local.appended_dated.lock().unwrap().clone();
    assert_eq!(appended.len(), 1);
    assert_eq!(appended[0].0, "Junk", "remote spam goes to Junk, past the filters");
    let results: Vec<_> = ledger(&svc).await.into_iter().map(|l| (l.0, l.2)).collect();
    assert!(results.contains(&("INBOX".into(), "lmtp".into())));
    assert!(results.contains(&("[Gmail]/Spam".into(), "append".into())));
}

/// Over LMTP the remote read, starred and answered state travels in
/// X-Rave-Flags for the server's sieve_before script; a copy the message
/// came with (a sender marking their own mail read) is dropped.
#[tokio::test]
async fn lmtp_carries_the_remote_flags_and_drops_a_forged_header() {
    let e = env();
    let (port, mut rx) = lmtp::tests::fake_server("250 2.0.0 Saved\r\n").await;
    let remote = FakeRemote::gmail();
    let lmtp = LmtpTarget { host: "127.0.0.1".into(), port, recipient: "{login}".into() };
    // No login at hand: fetching in the background.
    let svc = service(Arc::clone(&e.db), remote.clone(), Some(lmtp));
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();

    remote.add("INBOX", Some("<read@x>"), "Read", 0, &["\\Seen", "\\Flagged", "\\Recent"]);
    remote.add("INBOX", Some("<forged@x>"), "Forged\r\nX-Rave-Flags: seen", 0, &[]);
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 2);

    let (_, read) = rx.recv().await.unwrap();
    assert!(read.starts_with(b"X-Rave-Flags: seen flagged\r\nX-Rave-Fetched-From: Gmail\r\n"), "{}", String::from_utf8_lossy(&read));
    let (_, forged) = rx.recv().await.unwrap();
    let text = String::from_utf8_lossy(&forged);
    assert!(text.starts_with("X-Rave-Fetched-From: Gmail\r\n"), "{text}");
    assert!(!text.to_ascii_lowercase().contains("x-rave-flags"), "{text}");
}

#[tokio::test]
async fn without_lmtp_or_a_login_mail_waits() {
    let e = env();
    let remote = FakeRemote::new();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<w@x>"), "Waits", 0, &[]);
    let err = run_account(&svc, USER, &account).await.unwrap_err();
    assert_eq!(err.code, codes::NEEDS_LOGIN);
    assert!(ledger(&svc).await.is_empty());
    // Once a login is at hand it comes.
    svc.note_session(USER, local_creds());
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 1);
}

#[tokio::test]
async fn wrong_password_is_reported() {
    let e = env();
    let remote = FakeRemote::new();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    remote.state.lock().unwrap().password = "changed".into();
    let err = svc.fetch_now(USER, account.id).await.unwrap_err();
    assert!(err.is_auth());
    let a = svc.load(USER, account.id).await.unwrap();
    assert_eq!(a.last_error_code.as_deref(), Some(codes::AUTH_FAILED));
}

#[tokio::test]
async fn gmail_cleanup_moves_known_mail_from_all_mail_to_trash() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    // Fetched by Rave (in the ledger), and still here, wherever the user filed it.
    let fetched = remote.add("[Gmail]/All Mail", Some("<fetched@x>"), "Fetched", 20, &[]);
    ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", fetched, "<fetched@x>", "append").await;
    cache_copy(&svc, &remote, "[Gmail]/All Mail", fetched, "Archive", 7, "<fetched@x>").await;
    // Here from the old scripts (in the cache).
    let local = remote.add("[Gmail]/All Mail", Some("<local@x>"), "Local", 20, &[]);
    cache_copy(&svc, &remote, "[Gmail]/All Mail", local, "INBOX", 1, "<local@x>").await;
    // Sent from Gmail's web mail: never reached this server.
    remote.add("[Gmail]/All Mail", Some("<websent@x>"), "Sent on the web", 20, &[]);
    remote.add("[Gmail]/All Mail", None, "No id", 20, &[]);
    // Too young.
    let young = remote.add("[Gmail]/All Mail", Some("<young@x>"), "Young", 2, &[]);
    cache_copy(&svc, &remote, "[Gmail]/All Mail", young, "INBOX", 2, "<young@x>").await;

    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!(p.folders, vec!["[Gmail]/All Mail".to_string()]);
    assert_eq!(p.trash.as_deref(), Some("[Gmail]/Trash"));
    assert_eq!((p.by_ledger, p.by_local, p.kept, p.moved), (1, 1, 2, 0));
    assert_eq!(p.kept_examples.len(), 2);
    assert!(remote.state.lock().unwrap().moves.is_empty(), "a preview moves nothing");

    let p = svc.cleanup_now(USER, account.id, 7, true).await.unwrap();
    assert_eq!(p.moved, 2);
    {
        let s = remote.state.lock().unwrap();
        assert_eq!(s.moves, vec![("[Gmail]/All Mail".to_string(), vec![fetched, local], "[Gmail]/Trash".to_string())]);
        assert_eq!(s.folders["[Gmail]/All Mail"].messages.len(), 3);
        assert_eq!(s.folders["[Gmail]/Trash"].messages.len(), 2);
        assert!(s.deletes.is_empty());
    }
    assert_eq!(svc.load(USER, account.id).await.unwrap().last_cleanup_moved, Some(2));
}

#[tokio::test]
async fn cleanup_without_all_mail_uses_inbox_and_sent_and_deletes_without_trash() {
    let e = env();
    let remote = FakeRemote::new();
    remote.folder("Sent", &["\\Sent"]);
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    let a = remote.add("INBOX", Some("<a@x>"), "A", 10, &[]);
    let b = remote.add("Sent", Some("<b@x>"), "B", 10, &[]);
    cache_copy(&svc, &remote, "INBOX", a, "INBOX", 1, "<a@x>").await;
    cache_copy(&svc, &remote, "Sent", b, "Sent", 1, "<b@x>").await;
    let p = svc.cleanup_now(USER, account.id, 7, true).await.unwrap();
    assert_eq!(p.folders, vec!["INBOX".to_string(), "Sent".to_string()]);
    assert!(p.trash.is_none());
    assert_eq!(p.moved, 2);
    assert_eq!(remote.state.lock().unwrap().deletes, vec![("INBOX".to_string(), vec![a]), ("Sent".to_string(), vec![b])]);
}

#[tokio::test]
async fn spam_moves_here_are_reported_both_ways_without_a_loop() {
    let e = env();
    let remote = FakeRemote::gmail();
    let local = Arc::new(MockImapClient::new());
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(true, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<s@x>"), "Buy now", 0, &[]);
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 1);

    // The sync caches it in INBOX: first sight only notes the place.
    cache(&svc, "INBOX", 7, "<s@x>").await;
    svc.report_spam_changes(USER).await;
    assert!(remote.state.lock().unwrap().moves.is_empty());

    // Moved to Junk here (by Rave or any mail program): reported.
    db::pool::with_user_db(&svc.db, USER, |c| db::messages::delete_message(c, "INBOX", 7)).await.unwrap();
    cache(&svc, "Junk", 3, "<s@x>").await;
    svc.report_spam_changes(USER).await;
    assert_eq!(remote.uids("INBOX").len(), 0);
    assert_eq!(remote.uids("[Gmail]/Spam").len(), 1);
    // Reported once.
    svc.report_spam_changes(USER).await;
    assert_eq!(remote.state.lock().unwrap().moves.len(), 1);

    // It is now in the source's spam folder: not fetched again.
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!(r.fetched, 0);
    assert_eq!(local.appended_dated.lock().unwrap().len(), 1);

    // Not spam after all: back to the source's INBOX.
    db::pool::with_user_db(&svc.db, USER, |c| db::messages::delete_message(c, "Junk", 3)).await.unwrap();
    cache(&svc, "INBOX", 8, "<s@x>").await;
    svc.report_spam_changes(USER).await;
    assert_eq!(remote.uids("INBOX").len(), 1);
    assert_eq!(remote.uids("[Gmail]/Spam").len(), 0);
}

#[tokio::test]
async fn mail_filed_in_junk_here_on_delivery_is_not_reported() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<f@x>"), "Filtered", 0, &[]);
    run_account(&svc, USER, &account).await.unwrap();
    // The server's own filter put it in Junk.
    cache(&svc, "Junk", 1, "<f@x>").await;
    svc.report_spam_changes(USER).await;
    assert!(remote.state.lock().unwrap().moves.is_empty());
}

#[tokio::test]
async fn an_unsafe_message_id_does_not_stop_spam_reports() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    remote.add("INBOX", Some("<good@x>"), "Good", 0, &[]);
    // A row from before the check, with a folded (CRLF) Message-ID.
    let id = account.id;
    db::pool::with_user_db(&svc.db, USER, move |c| {
        for key in ["<bad@x>\r\n x", "<good@x>"] {
            c.execute(
                "INSERT INTO fetch_ledger (account_id, remote_folder, remote_uid, uid_validity, message_key, size, fetched_at, result, local_state)
                 VALUES (?1, 'INBOX', 1, 1, ?2, 1, strftime('%s','now'), 'append', 'ham')",
                rusqlite::params![id, key],
            )
            .unwrap();
        }
        Ok(())
    })
    .await
    .unwrap();
    cache(&svc, "Junk", 1, "<bad@x>\r\n x").await;
    cache(&svc, "Junk", 2, "<good@x>").await;
    svc.report_spam_changes(USER).await;
    assert_eq!(remote.uids("[Gmail]/Spam").len(), 1, "the good one is still reported");
    // The bad one is settled, not retried every minute.
    let states: Vec<Option<String>> = db::pool::with_user_db(&svc.db, USER, |c| {
        let mut st = c.prepare("SELECT local_state FROM fetch_ledger ORDER BY id").unwrap();
        Ok(st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect())
    })
    .await
    .unwrap();
    assert_eq!(states, vec![Some("spam".to_string()), Some("spam".to_string())]);
}

/// A message the server here refused (or one too large) stays at the source:
/// cleanup keeps it and says why, and the account shows it.
#[tokio::test]
async fn cleanup_keeps_mail_that_was_never_delivered() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    let refused = remote.add("[Gmail]/All Mail", Some("<refused@x>"), "Refused", 20, &[]);
    ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", refused, "<refused@x>", "rejected: 554 5.6.0 Message too big").await;
    let big = remote.add("[Gmail]/All Mail", Some("<big@x>"), "Big", 20, &[]);
    ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", big, "<big@x>", "skipped: too large (80.0 MB)").await;
    let p = svc.cleanup_now(USER, account.id, 7, true).await.unwrap();
    assert_eq!((p.by_ledger, p.not_delivered, p.kept, p.moved), (0, 2, 2, 0));
    assert!(p.kept_examples.iter().all(|k| k.reason == "not_delivered"));
    assert!(p.kept_examples.iter().any(|k| k.detail.as_deref() == Some("rejected: 554 5.6.0 Message too big")));
    assert!(remote.state.lock().unwrap().moves.is_empty());
    let id = account.id;
    let nd = db::pool::with_user_db(&svc.db, USER, move |c| Ok(fa::not_delivered(c, id))).await.unwrap();
    assert_eq!(nd.0, 2);
}

/// Someone who knows the Message-ID of the user's sent mail sends a forged
/// copy to the user: it lands in the Inbox and must not get the real sent
/// mail at the source thrown away. Neither must a copy from another sender.
#[tokio::test]
async fn a_forged_message_id_does_not_clean_up_real_mail() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    // The user's own sent mail at the source; the forged copy here is in INBOX.
    let sent = remote.add_from("[Gmail]/All Mail", "Anna <anna@gmail.example>", "<sent@x>", "Offert", 20);
    cache_copy(&svc, &remote, "[Gmail]/All Mail", sent, "INBOX", 1, "<sent@x>").await;
    // Mail from someone else; the copy here has another sender.
    let other = remote.add("[Gmail]/All Mail", Some("<other@x>"), "Other", 20, &[]);
    cache_copy(&svc, &remote, "[Gmail]/All Mail", other, "INBOX", 2, "<other@x>").await;
    db::pool::with_user_db(&svc.db, USER, |c| {
        c.execute("UPDATE messages SET from_address = 'mallory@example.com' WHERE message_id = '<other@x>'", []).unwrap();
        Ok(())
    })
    .await
    .unwrap();
    // A ledger row of the same ID but another message (size) does not count either.
    let twin = remote.add("[Gmail]/All Mail", Some("<twin@x>"), "Twin", 20, &[]);
    ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", twin, "<twin@x>", "append").await;
    db::pool::with_user_db(&svc.db, USER, |c| {
        c.execute("UPDATE fetch_ledger SET size = size + 50000 WHERE message_key = '<twin@x>'", []).unwrap();
        Ok(())
    })
    .await
    .unwrap();
    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_ledger, p.by_local, p.kept), (0, 0, 3), "{p:?}");

    // The real copy in Sent here does count.
    cache_copy(&svc, &remote, "[Gmail]/All Mail", sent, "Sent", 9, "<sent@x>").await;
    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_local, p.kept), (1, 2));
}

/// The ledger alone does not trash mail at the source: the copy here must
/// still be here (in any folder, also mail from the user's own address), or
/// have been deleted on purpose (for good in Rave, or from the Trash). One
/// that is just gone, or deleted outside the Trash by another mail program,
/// keeps the source copy, and the preview says which.
#[tokio::test]
async fn cleanup_needs_the_copy_here_or_a_deliberate_deletion() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    let mut uids = Vec::new();
    for (i, id) in ["<here@x>", "<gone@x>", "<deleted@x>", "<elsewhere@x>", "<trash@x>", "<self@x>", "<pending@x>"].into_iter().enumerate() {
        let uid = if id == "<self@x>" {
            remote.add_from("[Gmail]/All Mail", "Anna <anna@gmail.example>", id, "To myself", 20)
        } else {
            remote.add("[Gmail]/All Mail", Some(id), id, 20, &[])
        };
        let result = if id == "<pending@x>" { "pending" } else { "append" };
        ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", uid, id, result).await;
        if id != "<gone@x>" && id != "<pending@x>" {
            let folder = if id == "<trash@x>" { "Trash" } else { "INBOX" };
            cache_copy(&svc, &remote, "[Gmail]/All Mail", uid, folder, i as u32 + 1, id).await;
        }
        uids.push(uid);
    }
    db::pool::with_user_db(&svc.db, USER, |c| {
        c.execute("UPDATE folders SET flags = '\\Trash' WHERE name = 'Trash'", []).unwrap();
        // Deleted for good in Rave.
        fa::record_deleted(c, "INBOX", Some(&[3]), fa::origin::USER, 0)?;
        // Vanished on the server: from INBOX (another mail program), and from the Trash.
        fa::record_vanished(c, "INBOX", &[4], 0)?;
        fa::record_vanished(c, "Trash", &[5], 0)?;
        c.execute("DELETE FROM messages WHERE uid IN (3, 4, 5)", []).unwrap();
        Ok(())
    })
    .await
    .unwrap();

    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_ledger, p.by_deleted, p.missing_here, p.not_delivered, p.kept), (2, 2, 2, 1, 3), "{p:?}");
    let reason = |subject: &str| p.kept_examples.iter().find(|k| k.subject == subject).map(|k| k.reason);
    assert_eq!(reason("<gone@x>"), Some("missing_here"));
    assert_eq!(reason("<elsewhere@x>"), Some("deleted_elsewhere"));
    assert_eq!(reason("<pending@x>"), Some("not_delivered"));

    let p = svc.cleanup_now(USER, account.id, 7, true).await.unwrap();
    assert_eq!(p.moved, 4);
    let moved = remote.state.lock().unwrap().moves[0].1.clone();
    assert_eq!(moved, vec![uids[0], uids[2], uids[4], uids[5]]);
}

/// A tombstone is only written for mail the ledger has, and only one of the
/// same message counts (a forged copy's deletion is another sender).
#[tokio::test]
async fn deletion_records_are_kept_for_fetched_mail_only() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    let fetched = remote.add("[Gmail]/All Mail", Some("<f@x>"), "F", 20, &[]);
    ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", fetched, "<f@x>", "lmtp").await;
    cache_copy(&svc, &remote, "[Gmail]/All Mail", fetched, "INBOX", 1, "<f@x>").await;
    cache(&svc, "INBOX", 2, "<not-fetched@x>").await;
    let n = db::pool::with_user_db(&svc.db, USER, |c| fa::record_deleted(c, "INBOX", None, fa::origin::USER, 0)).await.unwrap();
    assert_eq!(n, 1);
    // Another message of that ID (a forgery from someone else) deleted for good.
    db::pool::with_user_db(&svc.db, USER, |c| {
        c.execute("UPDATE fetch_tombstones SET from_address = 'mallory@example.com'", []).unwrap();
        c.execute("DELETE FROM messages", []).unwrap();
        Ok(())
    })
    .await
    .unwrap();
    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_deleted, p.missing_here), (0, 1));
}

/// Delivery and its ledger result are two steps. A crash between them leaves
/// the row `pending`: the next run finds the message here and records it,
/// instead of delivering it twice; one that did not arrive is delivered again.
#[tokio::test]
async fn a_crash_between_delivery_and_ledger_is_checked_not_redelivered() {
    let e = env();
    let remote = FakeRemote::new();
    let local = Arc::new(MockImapClient::new());
    let svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    let arrived = remote.add("INBOX", Some("<arrived@x>"), "Arrived", 0, &[]);
    let lost = remote.add("INBOX", Some("<lost@x>"), "Lost", 0, &[]);
    // The crash: both rows pending, only the first message delivered here.
    for (uid, key) in [(arrived, "<arrived@x>"), (lost, "<lost@x>")] {
        ledger_row(&svc, &remote, account.id, "INBOX", uid, key, "pending").await;
    }
    cache_copy(&svc, &remote, "INBOX", arrived, "INBOX", 1, "<arrived@x>").await;
    let p = svc.cleanup_now(USER, account.id, 0, false).await.unwrap();
    assert_eq!(p.by_ledger + p.by_local + p.by_deleted, 0, "pending never counts for cleanup");

    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!((r.fetched, r.skipped), (1, 1));
    let appended = local.appended_dated.lock().unwrap().clone();
    assert_eq!(appended.len(), 1);
    assert!(String::from_utf8_lossy(&appended[0].1).contains("<lost@x>"));
    let mut rows = ledger(&svc).await;
    rows.sort();
    assert_eq!(rows, vec![("INBOX".into(), "<arrived@x>".into(), "local".into()), ("INBOX".into(), "<lost@x>".into(), "append".into())]);
}

#[tokio::test]
async fn cleanup_skips_a_folder_renumbered_before_the_move() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    let m = remote.add("[Gmail]/All Mail", Some("<m@x>"), "M", 20, &[]);
    ledger_row(&svc, &remote, account.id, "[Gmail]/All Mail", m, "<m@x>", "append").await;
    cache_copy(&svc, &remote, "[Gmail]/All Mail", m, "INBOX", 1, "<m@x>").await;
    // Planned on the first SELECT, renumbered by the second.
    remote.state.lock().unwrap().renumber_on_select = Some(("[Gmail]/All Mail".into(), 2));
    let p = svc.cleanup_now(USER, account.id, 7, true).await.unwrap();
    assert_eq!((p.by_ledger, p.moved), (1, 0));
    assert!(remote.state.lock().unwrap().moves.is_empty());
}

/// The LMTP server refuses the recipient (wrong LMTP_RECIPIENT): a setup
/// error. Nothing is recorded, so the mail comes once the setup is fixed.
#[tokio::test]
async fn a_refused_lmtp_recipient_stops_without_recording() {
    let e = env();
    let (port, _rx) = lmtp::tests::fake_server("250 2.0.0 Saved\r\n").await;
    let remote = FakeRemote::new();
    let lmtp = LmtpTarget { host: "127.0.0.1".into(), port, recipient: "nobody@{local}".into() };
    let svc = service(Arc::clone(&e.db), remote.clone(), Some(lmtp));
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<a@x>"), "A", 0, &[]);
    let err = svc.fetch_now(USER, account.id).await.unwrap_err();
    assert_eq!(err.code, codes::RECIPIENT_REFUSED);
    assert!(ledger(&svc).await.is_empty());
    assert_eq!(svc.load(USER, account.id).await.unwrap().last_error_code.as_deref(), Some(codes::RECIPIENT_REFUSED));
}

/// A full mailbox (552 5.2.2) is temporary: nothing recorded, retried later.
/// A message refused for itself is recorded as rejected and stays at the source.
#[tokio::test]
async fn lmtp_quota_is_temporary_and_a_refused_message_is_recorded() {
    let e = env();
    let remote = FakeRemote::new();
    let (port, _rx) = lmtp::tests::fake_server("552 5.2.2 <anna@here> Mailbox is full\r\n").await;
    let svc = service(Arc::clone(&e.db), remote.clone(), Some(LmtpTarget { host: "127.0.0.1".into(), port, recipient: "{login}".into() }));
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<a@x>"), "A", 0, &[]);
    let err = run_account(&svc, USER, &account).await.unwrap_err();
    assert_eq!(err.code, crate::error::codes::QUOTA_EXCEEDED);
    assert!(ledger(&svc).await.is_empty());

    let (port, _rx) = lmtp::tests::fake_server("554 5.6.0 Message refused\r\n").await;
    let svc = service(Arc::clone(&e.db), remote.clone(), Some(LmtpTarget { host: "127.0.0.1".into(), port, recipient: "{login}".into() }));
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!((r.fetched, r.rejected), (0, 1));
    assert_eq!(ledger(&svc).await[0].2, "rejected: 554 5.6.0 Message refused");
}

/// Messages over the size limit are not downloaded, also when RFC822.SIZE
/// understates them; they are recorded and never cleaned up.
#[tokio::test]
async fn too_large_messages_stay_at_the_source() {
    let e = env();
    let remote = FakeRemote::new();
    let local = Arc::new(MockImapClient::new());
    let mut svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.max_message_bytes = 300;
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    let big = remote.add("INBOX", Some("<big@x>"), &"x".repeat(400), 0, &[]);
    let liar = remote.add("INBOX", Some("<liar@x>"), &"y".repeat(400), 0, &[]);
    remote.state.lock().unwrap().folders.get_mut("INBOX").unwrap().messages.get_mut(&liar).unwrap().reported_size = Some(100);
    remote.add("INBOX", Some("<small@x>"), "small", 0, &[]);
    let r = run_account(&svc, USER, &account).await.unwrap();
    assert_eq!((r.fetched, r.too_large), (1, 2));
    assert_eq!(local.appended_dated.lock().unwrap().len(), 1);
    let results: Vec<String> = ledger(&svc).await.into_iter().map(|l| l.2).collect();
    assert_eq!(results.iter().filter(|r| r.starts_with("skipped: too large")).count(), 2);
    let _ = big;
    // Not fetched again either.
    assert_eq!(run_account(&svc, USER, &account).await.unwrap(), cycle::Report::default());
}

/// Message bodies are downloaded only with a permit from the server-wide
/// limit (FETCH_MAX_PARALLEL_DOWNLOADS): with none free, the fetch waits.
#[tokio::test]
async fn downloads_wait_for_the_server_wide_limit() {
    let e = env();
    let remote = FakeRemote::new();
    let local = Arc::new(MockImapClient::new());
    let mut svc = service_with(Arc::clone(&e.db), remote.clone(), None, local.clone());
    svc.downloads = Arc::new(tokio::sync::Semaphore::new(1));
    svc.note_session(USER, local_creds());
    let account = add_account(&svc, fields(false, None)).await;
    run_account(&svc, USER, &account).await.unwrap();
    remote.add("INBOX", Some("<w@x>"), "Waits", 0, &[]);
    let held = svc.downloads.clone().acquire_owned().await.unwrap();
    let blocked = tokio::time::timeout(std::time::Duration::from_millis(300), run_account(&svc, USER, &account)).await;
    assert!(blocked.is_err(), "waits while no permit is free");
    assert!(local.appended_dated.lock().unwrap().is_empty());
    drop(held);
    assert_eq!(run_account(&svc, USER, &account).await.unwrap().fetched, 1);
}

/// A send-as alias that is no Rave identity: Gmail's All Mail mixes sent and
/// received mail, so the senders of the source's Sent folder count as the
/// user's own, and a forged copy here in the Inbox does not count.
#[tokio::test]
async fn an_alias_seen_in_the_source_sent_folder_needs_a_sent_copy() {
    let e = env();
    let remote = FakeRemote::gmail();
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    remote.add_from("[Gmail]/Sent Mail", "Anna <henrik@alias.example>", "<recent@x>", "Recent", 1);
    let sent = remote.add_from("[Gmail]/All Mail", "Anna <henrik@alias.example>", "<old@x>", "Old offer", 20);
    cache_copy(&svc, &remote, "[Gmail]/All Mail", sent, "INBOX", 1, "<old@x>").await;
    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_local, p.kept), (0, 1), "{p:?}");
    cache_copy(&svc, &remote, "[Gmail]/All Mail", sent, "Sent", 2, "<old@x>").await;
    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_local, p.kept), (1, 0));
}

/// Without All Mail: whatever is in the source's Sent folder needs its copy
/// in Sent here, also from an address Rave does not know.
#[tokio::test]
async fn mail_in_the_source_sent_folder_needs_a_sent_copy() {
    let e = env();
    let remote = FakeRemote::new();
    remote.folder("Sent", &["\\Sent"]);
    let svc = service(Arc::clone(&e.db), remote.clone(), None);
    let account = add_account(&svc, fields(false, None)).await;
    let m = remote.add_from("Sent", "Someone <someone@unknown.example>", "<s@x>", "Sent from the web", 20);
    cache_copy(&svc, &remote, "Sent", m, "INBOX", 1, "<s@x>").await;
    let p = svc.cleanup_now(USER, account.id, 7, false).await.unwrap();
    assert_eq!((p.by_local, p.kept), (0, 1));
}
