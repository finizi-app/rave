//! "Import the whole account" against a Gmail-like in-memory server
//! (`fake.rs`: X-GM-EXT-1, labels, categories, a localised All Mail) and the
//! mock IMAP client as the mailbox here.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::fake::{service_with, FakeRemote};
use super::import::{self, Clock, Outcome, RunState};
use super::*;
use crate::db::fetch_accounts::{self as fa, AccountFields};
use crate::db::fetch_import::{self as fi, state};
use crate::imap::client::mock::MockImapClient;

const USER: &str = "ab12cd";
const ALL: &str = "[Gmail]/Alla mail";

struct FakeClock(AtomicI64);

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl FakeClock {
    fn at(t: i64) -> Self {
        FakeClock(AtomicI64::new(t))
    }
    fn advance(&self, secs: i64) {
        self.0.fetch_add(secs, Ordering::Relaxed);
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    svc: FetchService,
    remote: FakeRemote,
    local: Arc<MockImapClient>,
    id: i64,
    clock: FakeClock,
    stop: AtomicBool,
}

fn fields(auth: &str) -> AccountFields {
    AccountFields {
        name: "Gmail".into(),
        host: "imap.gmail.example".into(),
        port: 993,
        security: "tls".into(),
        username: "anna@gmail.example".into(),
        auth: auth.into(),
        fetch_spam: false,
        enabled: true,
        apply_filters: true,
        cleanup_days: None,
        backfill_days: None,
        local_login: "anna@here.example".into(),
        deliver_folder: None,
        mirror_deletes: None,
    }
}

async fn env_with(remote: FakeRemote, local: MockImapClient, auth: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_str().unwrap().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let db = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    let local = Arc::new(local);
    let svc = service_with(Arc::clone(&db), remote.clone(), None, local.clone());
    svc.note_session(
        USER,
        ImapCredentials { host: "mail.here".into(), port: 993, tls: true, email: "anna@here.example".into(), password: "pw".into() },
    );
    let seal = svc.sealer(USER);
    let f = fields(auth);
    let id = db::pool::with_user_db(&db, USER, move |c| fa::insert_account_sealed(c, &f, |id| seal(id, b"secret"), 1)).await.unwrap();
    Env { _tmp: tmp, svc, remote, local, id, clock: FakeClock::at(1_800_000_000), stop: AtomicBool::new(false) }
}

async fn env(remote: FakeRemote) -> Env {
    env_with(remote, MockImapClient::new(), "password").await
}

impl Env {
    async fn q<T: Send + 'static>(&self, f: impl FnOnce(&rusqlite::Connection) -> Result<T, String> + Send + 'static) -> T {
        db::pool::with_user_db(&self.svc.db, USER, f).await.unwrap()
    }

    async fn start(&self) {
        let (id, now) = (self.id, self.clock.now());
        self.q(move |c| fi::start(c, id, now)).await;
    }

    async fn run(&self, rs: &mut RunState) -> Outcome {
        import::run_once(&self.svc, USER, self.id, &self.clock, rs, &self.stop).await
    }

    async fn counts(&self) -> fi::Counts {
        let id = self.id;
        self.q(move |c| fi::counts(c, id)).await
    }

    async fn job(&self) -> fi::ImportJob {
        let id = self.id;
        self.q(move |c| fi::get_job(c, id)).await.unwrap()
    }

    /// What was appended here: (folder, message as text, flags).
    fn appended(&self) -> Vec<(String, String, Vec<String>)> {
        self.local.appended_dated.lock().unwrap().iter().map(|(f, m, fl, _)| (f.clone(), String::from_utf8_lossy(m).into_owned(), fl.clone())).collect()
    }

    fn appended_subject(&self, subject: &str) -> Option<(String, String, Vec<String>)> {
        self.appended().into_iter().find(|(_, m, _)| m.contains(&format!("Subject: {subject}\r\n")))
    }

    async fn keyword_of(&self, tag: &str) -> String {
        let tag = tag.to_string();
        self.q(move |c| Ok(db::tags::all_tags(c)?.into_iter().find(|t| t.name == tag).map(|t| t.keyword).unwrap_or_default())).await
    }
}

/// A Gmail account with one of everything.
fn mailbox() -> FakeRemote {
    let r = FakeRemote::gmail_localised();
    r.add_gmail(ALL, Some("<inbox@x.example>"), "Inbox mail", 30, &["\\Seen"], &["\\Inbox", "R&AOQ-kningar"]);
    r.add_gmail(ALL, Some("<sent@x.example>"), "Sent mail", 29, &["\\Seen"], &["\\Sent"]);
    r.add_gmail(ALL, Some("<both@x.example>"), "Sent to myself", 28, &[], &["\\Inbox", "\\Sent"]);
    r.add_gmail(ALL, Some("<draft@x.example>"), "A draft", 27, &[], &["\\Draft"]);
    r.add_gmail(ALL, Some("<promo@x.example>"), "Sale", 26, &[], &["\\Inbox", "cat:promotions"]);
    r.add_gmail(ALL, Some("<archived@x.example>"), "Archived", 25, &["\\Seen", "\\Flagged"], &["Jobb/Kunder &AOUA5AD2-", "\\Important"]);
    r.add_gmail(ALL, None, "No Message-ID", 24, &[], &["\\Starred"]);
    r
}

#[tokio::test]
async fn gmail_is_imported_once_with_places_flags_tags_and_headers() {
    let e = env(mailbox()).await;
    e.start().await;
    let mut rs = RunState::default();
    assert_eq!(e.run(&mut rs).await, Outcome::Done);

    let where_ = |s: &str| e.appended_subject(s).map(|(f, _, _)| f);
    assert_eq!(where_("Inbox mail").as_deref(), Some("INBOX"));
    assert_eq!(where_("Sent mail").as_deref(), Some("Sent"));
    assert_eq!(where_("Sent to myself").as_deref(), Some("INBOX"), "Inbox and Sent: INBOX");
    assert_eq!(where_("A draft"), None, "drafts are skipped");
    assert_eq!(where_("Sale").as_deref(), Some("Archive"), "a category leaves the Inbox");
    assert_eq!(where_("Archived").as_deref(), Some("Archive"));
    assert_eq!(where_("No Message-ID").as_deref(), Some("Archive"));
    assert_eq!(e.appended().len(), 6);
    assert!(e.local.created_folders.lock().unwrap().contains(&"Archive".to_string()), "Archive made when missing");

    // Labels became tags (keywords), made as they were needed.
    let (_, inbox, flags) = e.appended_subject("Inbox mail").unwrap();
    let bills = e.keyword_of("Räkningar").await;
    assert!(!bills.is_empty());
    assert_eq!(flags, vec!["\\Seen".to_string(), bills]);
    let (_, archived, flags) = e.appended_subject("Archived").unwrap();
    assert!(flags.contains(&"\\Flagged".to_string()) && flags.contains(&e.keyword_of("Jobb/Kunder åäö").await));
    let (_, _, flags) = e.appended_subject("Sale").unwrap();
    assert_eq!(flags, vec![e.keyword_of("Promotions").await]);
    assert_eq!(e.appended_subject("No Message-ID").unwrap().2, vec!["\\Flagged".to_string()], "\\Starred is the star");
    // The labels and Gmail's ids are kept in headers at the top.
    let msgid = e.remote.msgid(ALL, 1);
    assert!(inbox.starts_with(&format!("X-Rave-Fetched-From: Gmail\r\nX-Gmail-Labels: Inbox,Räkningar\r\nX-GM-MSGID: {msgid}\r\nX-GM-THRID: {msgid}\r\nFrom:")), "{inbox}");
    assert!(archived.contains("X-Gmail-Labels: Important,Jobb/Kunder åäö\r\n"));
    // The original arrival time.
    assert!(e.local.appended_dated.lock().unwrap().iter().all(|(_, _, _, d)| d.as_deref().is_some_and(|d| d.starts_with('"') && d.len() == 28)));

    let c = e.counts().await;
    assert_eq!((c.processed, c.imported, c.drafts, c.failed, c.already_here), (7, 6, 1, 0, 0));
    let job = e.job().await;
    assert_eq!((job.state.as_str(), job.total_estimate, job.tags_ok), (state::DONE, Some(7), Some(true)));
    // Nothing changed at the source.
    {
        let s = e.remote.state.lock().unwrap();
        assert!(s.moves.is_empty() && s.deletes.is_empty());
        assert_eq!(s.folders[ALL].messages.len(), 7);
    }

    // Run again: nothing is downloaded or imported twice.
    e.start().await;
    let downloads = e.remote.state.lock().unwrap().downloads.len();
    assert_eq!(e.run(&mut rs).await, Outcome::Done);
    assert_eq!(e.appended().len(), 6);
    assert_eq!(e.remote.state.lock().unwrap().downloads.len(), downloads);
    assert_eq!(e.counts().await.imported, 6);
}

#[tokio::test]
async fn imported_mail_is_quiet() {
    let e = env(mailbox()).await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    // Marked before the APPEND by Message-ID, after it by APPENDUID.
    let (inbox_uid, archive_uid) = e
        .q(|c| {
            let uid = |f: &str, id: &str| -> Option<u32> {
                c.query_row("SELECT local_uid FROM fetch_ledger WHERE message_id = ?1 AND local_folder = ?2", [id, f], |r| r.get(0)).ok()
            };
            Ok((uid("INBOX", "<inbox@x.example>"), uid("Archive", "<archived@x.example>")))
        })
        .await;
    let (inbox_uid, archive_uid) = (inbox_uid.unwrap(), archive_uid.unwrap());
    e.q(move |c| {
        assert!(fi::is_quiet(c, "INBOX", inbox_uid, None));
        assert!(fi::is_quiet(c, "Archive", archive_uid, None));
        assert!(fi::is_quiet(c, "INBOX", 9999, Some("<inbox@x.example>")));
        assert!(!fi::is_quiet(c, "INBOX", 9999, Some("<new@x.example>")));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn without_appenduid_the_message_id_keeps_it_quiet() {
    let e = env_with(mailbox(), MockImapClient::new().without_appenduid(), "password").await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    e.q(|c| {
        assert!(fi::is_quiet(c, "INBOX", 1, Some("<inbox@x.example>")));
        Ok(())
    })
    .await;
    assert_eq!(e.counts().await.imported, 6);
}

#[tokio::test]
async fn not_gmail_or_no_all_mail_is_a_clear_error() {
    let plain = FakeRemote::new();
    plain.add("INBOX", Some("<a@x.example>"), "Hi", 1, &[]);
    let e = env(plain).await;
    e.start().await;
    let Outcome::Failed(err) = e.run(&mut RunState::default()).await else { panic!() };
    assert_eq!(err.code, codes::IMPORT_NOT_GMAIL);
    assert_eq!(e.job().await.state, state::ERROR);

    let hidden = FakeRemote::gmail_localised();
    hidden.state.lock().unwrap().folders.remove(ALL);
    let e = env(hidden).await;
    e.start().await;
    let Outcome::Failed(err) = e.run(&mut RunState::default()).await else { panic!() };
    assert_eq!(err.code, codes::IMPORT_NO_ALL_MAIL);
    assert!(e.job().await.last_error.unwrap().contains("Show in IMAP"));
    assert!(import::estimate(&e.svc, USER, e.id).await.is_err());
}

#[tokio::test]
async fn the_estimate_counts_messages_size_and_days() {
    let r = mailbox();
    r.state.lock().unwrap().storage_used = Some(15 << 30);
    let mut e = env(r).await;
    e.svc.import_daily_bytes = 1000;
    let est = import::estimate(&e.svc, USER, e.id).await.unwrap();
    assert_eq!((est.folder.as_str(), est.messages, est.storage_used), (ALL, 7, Some(15 << 30)));
    assert!(est.bytes > 7 * 100);
    assert_eq!(est.days as u64, est.bytes.div_ceil(1000));
    let job = e.job().await;
    assert_eq!((job.state.as_str(), job.total_estimate), (state::OFFERED, Some(7)));
}

/// Sets the size the server reports for each message of All Mail, oldest first.
fn sizes(r: &FakeRemote, sizes: &[u32]) {
    let mut s = r.state.lock().unwrap();
    let all = s.folders.get_mut(ALL).unwrap();
    for (m, size) in all.messages.values_mut().zip(sizes) {
        m.reported_size = Some(*size);
    }
}

/// Years of small mail and a few recent ones with big attachments: the
/// estimate is the real sum, not the newest messages' average times the
/// count, and never more than the account's storage.
#[tokio::test]
async fn the_estimate_adds_up_every_size_and_stays_under_the_storage() {
    let r = mailbox();
    for i in 0..593 {
        r.add_gmail(ALL, None, &format!("Old {i}"), 4000 - i, &[], &[]);
    }
    // 600 messages (more than the 500 newest the estimate used to average):
    // 597 of 20 kB, the 3 newest of 25 MB.
    let mut all = vec![20_000u32; 597];
    all.extend([25_000_000; 3]);
    sizes(&r, &all);
    r.state.lock().unwrap().storage_used = Some(10 << 30);
    let e = env(r.clone()).await;
    let est = import::estimate(&e.svc, USER, e.id).await.unwrap();
    let real = 597 * 20_000 + 3 * 25_000_000;
    assert_eq!((est.messages, est.bytes), (600, real));
    assert_eq!(e.job().await.bytes_estimate, Some(real));
    assert_eq!(r.state.lock().unwrap().size_fetches, vec![600], "sizes only, all at once");

    // Gmail's storage (Drive and Photos included) is an upper bound.
    r.state.lock().unwrap().storage_used = Some(50_000_000);
    let est = import::estimate(&e.svc, USER, e.id).await.unwrap();
    assert_eq!((est.bytes, est.storage_used), (50_000_000, Some(50_000_000)));
}

/// A server refusing the size of every message: a sample spread over the
/// whole folder, so the newest big ones do not set the size of the rest.
#[tokio::test]
async fn the_estimate_samples_the_whole_folder_when_sizes_are_refused() {
    let r = mailbox();
    for i in 0..993 {
        r.add_gmail(ALL, None, &format!("Old {i}"), 4000 - i, &[], &[]);
    }
    let mut all = vec![10_000u32; 990];
    all.extend([30_000_000; 10]);
    sizes(&r, &all);
    r.state.lock().unwrap().refuse_sizes = 1;
    let e = env(r.clone()).await;
    let est = import::estimate(&e.svc, USER, e.id).await.unwrap();
    assert_eq!(r.state.lock().unwrap().size_fetches, vec![500], "one spread sample");
    // Every other message, from the first: 5 of the 10 big ones.
    assert_eq!(est.bytes, (495 * 10_000 + 5 * 30_000_000) / 500 * 1000);
}

/// Above `EXACT_SIZES` messages the sample is spread over every sequence
/// number, from the oldest to the newest, and the server is asked in chunks
/// when adding up.
#[tokio::test]
async fn folder_bytes_spreads_the_sample_and_chunks_the_sum() {
    let r = mailbox();
    for i in 0..25_000 - 7 {
        r.add(ALL, None, &format!("M {i}"), 1, &[]);
    }
    let mut all = vec![1_000u32; 24_000];
    all.extend([1_000_000; 1_000]);
    sizes(&r, &all);
    let mut s = r.session();
    s.select(ALL).await.unwrap();
    assert_eq!(import::folder_bytes(s.as_mut(), 25_000, true, 500).await.unwrap(), 24_000 * 1_000 + 1_000 * 1_000_000);
    assert_eq!(r.state.lock().unwrap().size_fetches, vec![10_000, 10_000, 5_000]);
    // 500 of 25 000: every 50th, so 20 of the newest thousand.
    let sampled = import::folder_bytes(s.as_mut(), 25_000, false, 500).await.unwrap();
    assert_eq!(sampled, (480 * 1_000 + 20 * 1_000_000) / 500 * 25_000);
    assert_eq!(import::folder_bytes(s.as_mut(), 0, true, 500).await.unwrap(), 0);
}

/// A message whose labels fail to parse, one whose headers cannot be read at
/// all, one that cannot be downloaded and one the server here refuses: each
/// is handled on its own, the rest is imported.
#[tokio::test]
async fn poison_messages_are_recorded_and_skipped() {
    let r = mailbox();
    let label_literal = r.add_gmail(ALL, Some("<literal@x.example>"), "Odd label", 20, &[], &["\\Inbox", "Weird \"label\""]);
    let unreadable = r.add_gmail(ALL, Some("<unreadable@x.example>"), "Unreadable", 19, &[], &["\\Inbox"]);
    let undownloadable = r.add_gmail(ALL, Some("<broken@x.example>"), "Broken", 18, &[], &[]);
    r.add_gmail(ALL, Some("<refused@x.example>"), "Refused here POISON", 17, &[], &[]);
    {
        let mut s = r.state.lock().unwrap();
        s.bad_labels.insert(label_literal);
        s.bad_meta.insert(unreadable);
        s.bad_body.insert(undownloadable);
    }
    let e = env(r).await;
    e.local.refuse_appends_containing("POISON");
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);

    // Read again without its labels: its system labels found by search.
    let (folder, msg, _) = e.appended_subject("Odd label").unwrap();
    assert_eq!(folder, "INBOX");
    assert!(msg.contains("X-Gmail-Labels: Inbox\r\n"));
    assert!(e.appended_subject("Unreadable").is_none());
    assert!(e.appended_subject("Broken").is_none());
    assert!(e.appended_subject("Refused").is_none());
    assert!(e.appended_subject("Inbox mail").is_some(), "the rest is imported");
    let c = e.counts().await;
    assert_eq!((c.imported, c.failed), (7, 3));
    let failures = e.q({
        let id = e.id;
        move |c| fi::failures(c, id, 10)
    })
    .await;
    assert!(failures.iter().any(|f| f.starts_with("failed: could not be read")), "{failures:?}");
    assert!(failures.iter().any(|f| f.starts_with("failed: could not be downloaded")));
    assert!(failures.iter().any(|f| f.starts_with("failed: refused here")));
    // Tried a few times, not forever.
    let tries = e.remote.state.lock().unwrap().downloads.iter().filter(|u| **u == undownloadable).count();
    assert_eq!(tries, 0, "the failing download never completed");
    // Run again: the failed ones are not tried again.
    e.start().await;
    let logins = e.remote.state.lock().unwrap().logins;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    assert_eq!(e.counts().await.failed, 3);
    assert!(e.remote.state.lock().unwrap().logins - logins <= 3, "no bisecting again");
}

#[tokio::test]
async fn mail_already_here_is_not_imported_again() {
    let r = mailbox();
    // Deleted here on purpose (after the ongoing fetch brought it, whose
    // ledger then went with a removed account).
    let deleted = r.add_gmail(ALL, Some("<deleted@x.example>"), "Deleted here", 10, &[], &["\\Inbox"]);
    // Fetched by the ongoing fetch of another account (POP copies).
    r.add_gmail(ALL, Some("<other@x.example>"), "From work", 9, &[], &["\\Inbox"]);
    // A copy in the mailbox here (same sender, Date and size).
    let copy = r.add_gmail(ALL, Some("<copy@x.example>"), "Copy here", 8, &[], &[]);
    let e = env(r.clone()).await;
    let (from, date, size) = r.copy_fields(ALL, copy);
    let (dfrom, ddate, dsize) = r.copy_fields(ALL, deleted);
    let work = e.q(|c| fa::insert_account(c, &AccountFields { username: "anna@work.example".into(), ..fields("password") }, b"x", 1)).await;
    e.q(move |c| {
        c.execute(
            "INSERT INTO fetch_ledger (account_id, remote_folder, remote_uid, uid_validity, message_key, size, fetched_at, result) VALUES (?1, 'INBOX', 1, 1, '<other@x.example>', 1, 1, 'append')",
            [work],
        )
        .map_err(|e| e.to_string())?;
        c.execute(
            "INSERT INTO fetch_tombstones (message_key, folder, from_address, date_epoch, size, origin, deleted_at) VALUES ('<deleted@x.example>', 'INBOX', ?1, ?2, ?3, 'user', 1)",
            rusqlite::params![dfrom, ddate, dsize],
        )
        .map_err(|e| e.to_string())?;
        db::folders::upsert_folder(c, db::folders::UpsertFolderParams { name: "Archive", delimiter: Some("/"), parent: None, flags_csv: "\\Archive", is_subscribed: true, total_count: 1, unread_count: 0, uid_validity: 1, highest_modseq: 0 })?;
        db::messages::upsert_message(c, "Archive", 5, db::messages::UpsertMessageParams { message_id: Some("<copy@x.example>"), in_reply_to: None, references_header: None, subject: "Copy here", from_address: &from, from_name: "", to_json: "[]", cc_json: "[]", date: "", date_epoch: date, flags_csv: "", size, has_attachments: false, snippet: "", reaction: None })
    })
    .await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    for s in ["Deleted here", "From work", "Copy here"] {
        assert!(e.appended_subject(s).is_none(), "{s} imported");
    }
    let c = e.counts().await;
    assert_eq!((c.imported, c.already_here, c.deleted_here), (6, 2, 1));
}

/// The same message under a new UID (UIDVALIDITY changed, or the folder
/// renumbered): the X-GM-MSGID ledger keeps it from coming twice.
#[tokio::test]
async fn a_renumbered_all_mail_imports_nothing_twice() {
    let e = env(mailbox()).await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    e.remote.renumber(ALL);
    e.remote.add_gmail(ALL, Some("<later@x.example>"), "Later", 1, &[], &["\\Inbox"]);
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    assert_eq!(e.appended().len(), 7, "only the new one");
    assert!(e.appended_subject("Later").is_some());
}

/// A small budget: the import waits for the rolling day (fake clock),
/// resumes where it stood after a restart, picks up mail filed above its top
/// while it waited (the upward pass), and imports nothing twice.
#[tokio::test]
async fn the_daily_budget_waits_and_a_restart_resumes() {
    let r = mailbox();
    let mut e = env(r).await;
    let one = e.remote.state.lock().unwrap().folders[ALL].messages[&1].raw.len() as u64;
    e.svc.import_daily_bytes = one * 2 + one / 2;
    e.start().await;
    let mut rs = RunState::default();
    let t0 = e.clock.now();
    let Outcome::Wait { until, reason } = e.run(&mut rs).await else { panic!() };
    assert_eq!(reason, "budget");
    assert_eq!(e.appended().len(), 2, "two fit in the day");
    assert_eq!(until, t0 + 86_400 + 1, "when the first download leaves the window");
    // Newest first.
    assert!(e.appended_subject("No Message-ID").is_some() && e.appended_subject("Archived").is_some());

    // Still waiting a bit later.
    e.clock.advance(3600);
    assert!(matches!(e.run(&mut rs).await, Outcome::Wait { reason: "budget", .. }));
    assert_eq!(e.appended().len(), 2);

    // New mail is filed while it waits (above the top it started from).
    e.remote.add_gmail(ALL, Some("<new@x.example>"), "Arrived meanwhile", 0, &[], &["\\Inbox"]);
    // A day later, after a restart (a new task state), with room for everything.
    e.clock.advance(86_400);
    e.svc.import_daily_bytes = import::DEFAULT_DAILY_BYTES;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    assert_eq!(e.appended().len(), 7);
    assert_eq!(e.appended().last().map(|(_, m, _)| m.contains("Subject: Arrived meanwhile")), Some(true), "the upward pass comes last");
    let ids: Vec<String> = e.appended().iter().filter_map(|(_, m, _)| m.lines().find(|l| l.starts_with("X-GM-MSGID")).map(String::from)).collect();
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "nothing twice");
}

/// A crash after the APPEND but before the result: the next run finds the
/// message here by its X-GM-MSGID header instead of storing it again.
#[tokio::test]
async fn a_message_begun_before_a_crash_is_found_here() {
    let r = FakeRemote::gmail_localised();
    let uid = r.add_gmail(ALL, Some("<a@x.example>"), "Begun", 3, &[], &["\\Inbox"]);
    let e = env(r).await;
    let msgid = e.remote.msgid(ALL, uid);
    let id = e.id;
    e.q(move |c| {
        fi::begin(
            c,
            &fi::ImportEntry {
                account_id: id,
                remote_folder: ALL.into(),
                remote_uid: uid,
                uid_validity: 1,
                key: format!("gm:{msgid}"),
                gm_msgid: Some(msgid.to_string()),
                message_id: Some("<a@x.example>".into()),
                size: 10,
                at: 1,
                result: "pending".into(),
                local_folder: Some("INBOX".into()),
                local_uid: None,
            },
        )
        .map(|_| ())
    })
    .await;
    // It did arrive before the crash.
    e.local.appended_dated.lock().unwrap().push(("INBOX".into(), format!("X-GM-MSGID: {msgid}\r\nSubject: Begun\r\n\r\nx").into_bytes(), vec![], None));
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    assert_eq!(e.appended().len(), 1, "not stored again");
    assert_eq!(e.counts().await.imported, 1);
    assert!(e.remote.state.lock().unwrap().downloads.is_empty());
}

#[tokio::test]
async fn gmail_lockout_backs_off_for_hours() {
    let e = env(mailbox()).await;
    e.remote.state.lock().unwrap().connect_error =
        Some(FetchError::new(codes::PROTOCOL, "The other server limits this account for now").with_detail("[ALERT] Account exceeded command or bandwidth limits"));
    e.start().await;
    let mut rs = RunState::default();
    let now = e.clock.now();
    assert_eq!(e.run(&mut rs).await, Outcome::Wait { until: now + 3600, reason: "lockout" });
    assert_eq!(e.run(&mut rs).await, Outcome::Wait { until: now + 7200, reason: "lockout" });
    assert!(e.job().await.last_error.unwrap().contains("bandwidth"));
    // A plain connection failure backs off in minutes.
    e.remote.state.lock().unwrap().connect_error = Some(FetchError::new(codes::PROTOCOL, "connection reset"));
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Wait { until: now + 60, reason: "backoff" });
    // Gone: it runs again, and the error is cleared.
    e.remote.state.lock().unwrap().connect_error = None;
    assert_eq!(e.run(&mut rs).await, Outcome::Done);
    assert_eq!(e.job().await.last_error, None);
}

#[tokio::test]
async fn oauth_sessions_are_renewed_and_a_dead_sign_in_waits() {
    let r = mailbox();
    let mut e = env_with(r, MockImapClient::new(), "google").await;
    e.svc.cache_token(USER, e.id, "secret", 24 * 3600);
    let one = e.remote.state.lock().unwrap().folders[ALL].messages[&1].raw.len() as u64;
    e.svc.import_daily_bytes = one * 3;
    e.start().await;
    let mut rs = RunState::default();
    assert!(matches!(e.run(&mut rs).await, Outcome::Wait { reason: "budget", .. }));
    // An hour later the token of the first session is old: a new one in the run.
    e.clock.advance(2 * 86_400);
    e.svc.import_daily_bytes = import::DEFAULT_DAILY_BYTES;
    let logins = e.remote.state.lock().unwrap().logins;
    assert_eq!(e.run(&mut rs).await, Outcome::Done);
    assert_eq!(e.remote.state.lock().unwrap().logins - logins, 1, "one login per run while the token is fresh");

    // The refresh token no longer works (no cached token, provider gone): sign in again.
    e.svc.tokens.forget_user(USER);
    e.start().await;
    let now = e.clock.now();
    assert_eq!(e.run(&mut rs).await, Outcome::Wait { until: now + 1800, reason: "sign_in" });
    assert_eq!(e.job().await.last_error_code.as_deref(), Some(codes::AUTH_FAILED));
}

#[tokio::test]
async fn an_old_oauth_session_is_renewed_between_batches() {
    let r = FakeRemote::gmail_localised();
    for i in 0..(import::BATCH as i64 + 5) {
        r.add_gmail(ALL, Some(&format!("<m{i}@x.example>")), &format!("M{i}"), 400 - i, &[], &[]);
    }
    let e = env_with(r, MockImapClient::new(), "google").await;
    e.svc.cache_token(USER, e.id, "secret", 24 * 3600);
    e.start().await;
    // A clock that jumps an hour on every look moves past the token's age.
    struct Jumpy(AtomicI64);
    impl Clock for Jumpy {
        fn now(&self) -> i64 {
            self.0.fetch_add(60, Ordering::Relaxed)
        }
    }
    let clock = Jumpy(AtomicI64::new(1_800_000_000));
    let logins = e.remote.state.lock().unwrap().logins;
    assert_eq!(import::run_once(&e.svc, USER, e.id, &clock, &mut RunState::default(), &e.stop).await, Outcome::Done);
    assert!(e.remote.state.lock().unwrap().logins - logins >= 2, "reconnected during the run");
    assert_eq!(e.appended().len(), import::BATCH + 5);
}

#[tokio::test]
async fn stop_keeps_what_was_imported_and_start_resumes() {
    let e = env(mailbox()).await;
    e.start().await;
    e.stop.store(true, Ordering::Relaxed);
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Stopped);
    e.stop.store(false, Ordering::Relaxed);
    let id = e.id;
    e.q(move |c| fi::set_state(c, id, state::STOPPED, 2)).await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Stopped, "a stopped job does not run");
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    assert_eq!(e.counts().await.imported, 6);
}

#[tokio::test]
async fn one_import_per_user_and_the_task_runs_it() {
    let e = env(mailbox()).await;
    let svc = Arc::new(e.svc);
    let other = db::pool::with_user_db(&svc.db, USER, |c| fa::insert_account(c, &AccountFields { username: "bob@gmail.example".into(), ..fields("password") }, b"x", 1)).await.unwrap();
    svc.import_start(USER, e.id).await.unwrap();
    let busy = svc.import_start(USER, other).await.unwrap_err();
    assert_eq!(busy.code, codes::IMPORT_BUSY);
    // The background task imports it.
    for _ in 0..100 {
        if !svc.importing(USER, e.id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let id = e.id;
    let job = db::pool::with_user_db(&svc.db, USER, move |c| fi::get_job(c, id)).await.unwrap().unwrap();
    assert_eq!(job.state, state::DONE);
    assert_eq!(e.local.appended_dated.lock().unwrap().len(), 6);
    svc.import_stop(USER, e.id).await.unwrap();
    // Now the other account may.
    svc.import_start(USER, other).await.unwrap();
    svc.import_stop(USER, other).await.unwrap();
}

/// Imported mail is never moved at the source by cleanup, though its copy is here.
#[tokio::test]
async fn cleanup_never_moves_imported_mail() {
    let r = FakeRemote::gmail_localised();
    let uid = r.add_gmail(ALL, Some("<old@x.example>"), "Old", 400, &[], &["\\Inbox"]);
    let e = env(r.clone()).await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    // The import's copy here, as Rave's cache sees it.
    let (from, date, size) = r.copy_fields(ALL, uid);
    e.q(move |c| {
        db::folders::upsert_folder(c, db::folders::UpsertFolderParams { name: "INBOX", delimiter: Some("/"), parent: None, flags_csv: "", is_subscribed: true, total_count: 1, unread_count: 0, uid_validity: 1, highest_modseq: 0 })?;
        db::messages::upsert_message(c, "INBOX", 1, db::messages::UpsertMessageParams { message_id: Some("<old@x.example>"), in_reply_to: None, references_header: None, subject: "Old", from_address: &from, from_name: "", to_json: "[]", cc_json: "[]", date: "", date_epoch: date, flags_csv: "", size: size + 200, has_attachments: false, snippet: "", reaction: None })
    })
    .await;
    let plan = e.svc.cleanup_now(USER, e.id, Some(30), true).await.unwrap();
    assert_eq!((plan.moved, plan.by_local, plan.by_ledger, plan.imported), (0, 0, 0, 1));
    assert_eq!(plan.kept_examples[0].reason, "imported");
    assert!(e.remote.state.lock().unwrap().moves.is_empty());
}

/// The ongoing INBOX fetch does not deliver again what the import brought.
#[tokio::test]
async fn the_inbox_fetch_skips_what_the_import_brought() {
    let r = FakeRemote::gmail_localised();
    r.add_gmail(ALL, Some("<dup@x.example>"), "Both", 1, &[], &["\\Inbox"]);
    let e = env(r.clone()).await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    // The same message seen by the INBOX fetch (e.g. its backfill).
    let id = e.id;
    let known = e.q(move |c| fa::ledger_known(c, id, &["<dup@x.example>".to_string()])).await;
    assert!(known.contains("<dup@x.example>"));
}

#[tokio::test]
async fn the_view_shows_progress_and_the_budget() {
    let e = env(mailbox()).await;
    e.start().await;
    assert_eq!(e.run(&mut RunState::default()).await, Outcome::Done);
    let (id, now) = (e.id, e.clock.now());
    let v = e.q(move |c| import::view(c, id, 1 << 30, now)).await.unwrap();
    assert_eq!((v.state.as_str(), v.counts.imported, v.counts.drafts, v.daily_bytes), (state::DONE, 6, 1, 1 << 30));
    assert!(v.bytes_today > 0 && v.bytes_today == v.counts.bytes);
    // Imports are not "not delivered" on the account card.
    assert_eq!(e.q(move |c| Ok(fa::not_delivered(c, id))).await.0, 0);
}
