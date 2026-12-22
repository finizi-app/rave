//! A CalDAV account's address books end to end against an in-process fake
//! server (calendars and address books, `127.0.0.1/32` allowlisted):
//! discovery of the address-book home through the principal, contacts made
//! from vCards (one taken over from Rave's own), changes and deletions on the
//! server, and writes back (surgical edits with `If-Match`, a 412 retried on
//! the fresh copy, new cards with `If-None-Match: *`, deletions), and turning
//! Contacts off.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;

use super::*;
use crate::dav::escape;
use crate::calendar::http::{CalendarHttp, PrivateHosts};
use crate::db::contacts::{Contact, Entry, Kind};
use crate::secret_box::SecretBox;

pub(crate) const USER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
pub(crate) const LOGIN: &str = "alex@example.com";
pub(crate) const PASSWORD: &str = "app-password-1";

const ANNA: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:anna\r\nFN:Anna Andersson\r\nN:Andersson;Anna;;;\r\n\
EMAIL;TYPE=INTERNET;TYPE=WORK:anna@work.example\r\nEMAIL;TYPE=INTERNET:anna@home.example\r\nTEL;TYPE=CELL:+46 70 1\r\n\
PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\nX-CUSTOM:kept\r\nEND:VCARD\r\n";
const BO: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:bo\r\nFN:Bo Berg\r\nEMAIL:bo@example.com\r\nORG:Berg AB\r\nEND:VCARD\r\n";
const NO_MAIL: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:plumber\r\nFN:The Plumber\r\nTEL:+46 8 555\r\nEND:VCARD\r\n";

pub(crate) struct Card {
    pub(crate) etag: u64,
    pub(crate) data: String,
}

pub(crate) struct Fake {
    pub(crate) cards: BTreeMap<String, Card>,
    ctag: u64,
    pub(crate) writable: bool,
    /// (method, name, If-Match, If-None-Match) of every write.
    pub(crate) writes: Vec<(String, String, Option<String>, Option<String>)>,
    /// The principal names no address-book home.
    no_books: bool,
    /// The next conditional PUT is refused once with 412 after the card was
    /// changed "elsewhere" to this.
    change_before_put: Option<String>,
    /// DELETEs refused (403), PUTs not.
    pub(crate) refuse_delete: bool,
    /// The next DELETE finds the card changed "elsewhere" to this first.
    pub(crate) change_before_delete: Option<String>,
    /// DELETEs are made but answered 500 (the answer lost).
    pub(crate) fail_after_delete: bool,
}

impl Fake {
    pub(crate) fn put(&mut self, name: &str, data: &str) {
        self.ctag += 1;
        let etag = self.cards.get(name).map_or(1, |c| c.etag + 1);
        self.cards.insert(name.into(), Card { etag, data: data.into() });
    }
}

pub(crate) type Shared = Arc<Mutex<Fake>>;

fn ms(inner: String) -> Response {
    (
        StatusCode::MULTI_STATUS,
        [("content-type", "application/xml; charset=utf-8")],
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:r="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">{inner}</d:multistatus>"#
        ),
    )
        .into_response()
}

fn resp(href: &str, props: &str) -> String {
    format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let i = s.find(a)? + a.len();
    let j = s[i..].find(b)? + i;
    Some(&s[i..j])
}

pub(crate) const BOOK: &str = "/addressbooks/alex/contacts/";

async fn handle(State(st): State<Shared>, method: Method, uri: Uri, headers: HeaderMap, body: String) -> Response {
    let mut st = st.lock().unwrap();
    let path = uri.path().to_string();
    if path == "/.well-known/caldav" || path == "/.well-known/carddav" {
        return (StatusCode::MOVED_PERMANENTLY, [("location", "/dav/")]).into_response();
    }
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    let want = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{LOGIN}:{PASSWORD}")));
    if auth != Some(want.as_str()) {
        return (StatusCode::UNAUTHORIZED, [("www-authenticate", r#"Basic realm="Fake""#)]).into_response();
    }
    let m = method.as_str();
    match (m, path.as_str()) {
        ("PROPFIND", "/" | "/dav/") => ms(resp(&path, "<d:resourcetype><d:collection/></d:resourcetype><d:current-user-principal><d:href>/principals/alex/</d:href></d:current-user-principal>")),
        ("PROPFIND", "/principals/alex/") => {
            let books = if st.no_books { "" } else { "<r:addressbook-home-set><d:href>/addressbooks/alex/</d:href></r:addressbook-home-set>" };
            ms(resp("/principals/alex/", &format!("<c:calendar-home-set><d:href>/calendars/alex/</d:href></c:calendar-home-set>{books}")))
        }
        ("PROPFIND", "/calendars/alex/") => ms(resp("/calendars/alex/", "<d:resourcetype><d:collection/></d:resourcetype>")
            + &*resp(
                "/calendars/alex/work/",
                r#"<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>Work</d:displayname><c:supported-calendar-component-set><c:comp name="VEVENT"/></c:supported-calendar-component-set><cs:getctag>c1</cs:getctag>"#,
            )),
        ("PROPFIND", "/calendars/alex/work/") => ms(resp("/calendars/alex/work/", "<d:resourcetype><d:collection/><c:calendar/></d:resourcetype><cs:getctag>c1</cs:getctag>")),
        ("PROPFIND", "/addressbooks/alex/") => {
            let write = if st.writable { "<d:privilege><d:write/></d:privilege>" } else { "" };
            ms(resp("/addressbooks/alex/", "<d:resourcetype><d:collection/></d:resourcetype>")
                + &*resp(
                    BOOK,
                    &format!(
                        "<d:resourcetype><d:collection/><r:addressbook/></d:resourcetype><d:displayname>Contacts</d:displayname><cs:getctag>b{}</cs:getctag>\
<d:current-user-privilege-set><d:privilege><d:read/></d:privilege>{write}</d:current-user-privilege-set>",
                        st.ctag
                    ),
                ))
        }
        ("PROPFIND", BOOK) => {
            let mut out = resp(BOOK, "<d:resourcetype><d:collection/><r:addressbook/></d:resourcetype>");
            for (name, c) in &st.cards {
                out.push_str(&resp(&format!("{BOOK}{name}"), &format!("<d:getetag>\"{}\"</d:getetag><d:resourcetype/>", c.etag)));
            }
            ms(out)
        }
        ("REPORT", BOOK) if body.contains("addressbook-multiget") => {
            let mut out = String::new();
            let mut rest = body.as_str();
            while let Some(h) = between(rest, "<d:href>", "</d:href>") {
                rest = &rest[rest.find("</d:href>").unwrap() + 9..];
                let name = h.trim_start_matches(BOOK);
                match st.cards.get(name) {
                    Some(c) => out.push_str(&resp(h, &format!("<d:getetag>\"{}\"</d:getetag><r:address-data>{}</r:address-data>", c.etag, escape(&c.data)))),
                    None => out.push_str(&format!("<d:response><d:href>{h}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>")),
                }
            }
            ms(out)
        }
        (_, p) if p.starts_with(BOOK) && p.len() > BOOK.len() => {
            let name = p[BOOK.len()..].to_string();
            let if_match = headers.get("if-match").and_then(|v| v.to_str().ok()).map(str::to_string);
            let if_none = headers.get("if-none-match").and_then(|v| v.to_str().ok()).map(str::to_string);
            if m == "PUT" || m == "DELETE" {
                st.writes.push((m.to_string(), name.clone(), if_match.clone(), if_none.clone()));
                if !st.writable || (m == "DELETE" && st.refuse_delete) {
                    return StatusCode::FORBIDDEN.into_response();
                }
                if m == "PUT"
                    && let Some(changed) = st.change_before_put.take()
                {
                    st.put(&name, &changed);
                }
                if m == "DELETE"
                    && let Some(changed) = st.change_before_delete.take()
                {
                    st.put(&name, &changed);
                }
            }
            let current = st.cards.get(&name).map(|c| format!("\"{}\"", c.etag));
            let ok = match (&if_match, &if_none) {
                (Some(e), _) => current.as_deref() == Some(e.as_str()),
                (None, Some(_)) => current.is_none(),
                (None, None) => true,
            };
            match m {
                "GET" => match st.cards.get(&name) {
                    Some(c) => (StatusCode::OK, [("etag", format!("\"{}\"", c.etag)), ("content-type", "text/vcard".into())], c.data.clone()).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                },
                "PUT" if !ok => StatusCode::PRECONDITION_FAILED.into_response(),
                "PUT" => {
                    let created = current.is_none();
                    st.put(&name, &body);
                    let etag = format!("\"{}\"", st.cards[&name].etag);
                    (if created { StatusCode::CREATED } else { StatusCode::NO_CONTENT }, [("etag", etag)]).into_response()
                }
                "DELETE" if current.is_none() => StatusCode::NOT_FOUND.into_response(),
                "DELETE" if !ok => StatusCode::PRECONDITION_FAILED.into_response(),
                "DELETE" => {
                    st.cards.remove(&name);
                    st.ctag += 1;
                    if st.fail_after_delete { StatusCode::INTERNAL_SERVER_ERROR.into_response() } else { StatusCode::NO_CONTENT.into_response() }
                }
                _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(crate) async fn serve() -> (String, Shared) {
    let mut fake = Fake { cards: BTreeMap::new(), ctag: 1, writable: true, writes: Vec::new(), no_books: false, change_before_put: None, refuse_delete: false, change_before_delete: None, fail_after_delete: false };
    fake.put("anna.vcf", ANNA);
    fake.put("bo.vcf", BO);
    fake.put("plumber.vcf", NO_MAIL);
    let shared: Shared = Arc::new(Mutex::new(fake));
    let app = axum::Router::new().fallback(handle).with_state(Arc::clone(&shared));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/"), shared)
}

struct Fixture {
    _tmp: tempfile::TempDir,
    pool: Arc<db::pool::DbPoolManager>,
    svc: Arc<CalDavAccounts>,
    id: i64,
}

async fn fixture(base: &str) -> Fixture {
    fixture_with(base, true, false).await
}

async fn fixture_with(base: &str, calendars: bool, contacts: bool) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let pool = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    let http = CalendarHttp::new(PrivateHosts::parse("127.0.0.1/32").unwrap()).unwrap();
    let svc = Arc::new(CalDavAccounts::new(http, SecretBox::derive(&[5u8; 32], "calendar-source-secret", false), Arc::clone(&pool)));
    let input = AddInput { url: base.into(), username: LOGIN.into(), password: PASSWORD.into(), name: Some("Server".into()), preset: Some("other".into()), refresh_minutes: None, calendars, contacts };
    let id = svc.add(USER, input).await.unwrap();
    Fixture { _tmp: tmp, pool, svc, id }
}

impl Fixture {
    async fn sync(&self) {
        assert!(self.svc.claim(USER, self.id));
        let r = self.svc.sync_claimed(USER, self.id).await;
        self.svc.release(USER, self.id);
        r.unwrap();
    }

    async fn contacts(&self) -> Vec<Contact> {
        let mut out = db::pool::with_user_db(&self.pool, USER, |c| crate::db::contacts::list_contacts(c, None, 100, 0)).await.unwrap();
        out.sort_by(|a, b| a.email.cmp(&b.email));
        out
    }

    async fn contact(&self, email: &'static str) -> Option<Contact> {
        db::pool::with_user_db(&self.pool, USER, move |c| crate::db::contacts::get_contact_by_email(c, email)).await.unwrap()
    }

    async fn save_local(&self, c: Contact) {
        db::pool::with_user_db(&self.pool, USER, move |conn| crate::db::contacts::upsert_contact(conn, &c)).await.unwrap();
    }

    async fn view(&self) -> contacts::ContactsView {
        let id = self.id;
        db::pool::with_user_db(&self.pool, USER, move |c| contacts::view(c, id)).await.unwrap()
    }
}

fn local(id: &str, email: &str, name: &str) -> Contact {
    Contact { id: id.into(), email: email.into(), name: name.into(), is_favorite: true, contact_count: 7, source: "manual".into(), ..Contact::default() }
}

#[tokio::test]
async fn address_books_become_contacts_both_ways() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    // Rave's own contact with Bo's address: taken over, its favourite mark kept.
    f.save_local(local("mine-bo", "bo@example.com", "Bo")).await;
    f.save_local(local("mine-cid", "cid@example.com", "Cid")).await;

    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    let v = f.view().await;
    assert!(v.enabled);
    assert_eq!(v.status.as_deref(), Some("pending"));
    assert_eq!(v.books.iter().map(|b| (b.name.as_str(), b.can_write)).collect::<Vec<_>>(), [("Contacts", true)]);

    f.sync().await;
    let v = f.view().await;
    assert_eq!((v.status.as_deref(), v.books[0].contacts), (Some("ok"), 3), "the card without an address is a contact too");
    let anna = f.contact("anna@work.example").await.unwrap();
    assert_eq!((anna.name.as_str(), anna.source.as_str()), ("Anna Andersson", "carddav"));
    assert_eq!(anna.email_kind, Kind::of(&["work"]));
    assert_eq!(anna.emails, [Entry::new("anna@home.example", &[])]);
    assert_eq!(anna.phones, [Entry::new("+46 70 1", &["cell"])]);
    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!((bo.id.as_str(), bo.name.as_str(), bo.company.as_str(), bo.is_favorite, bo.contact_count), ("mine-bo", "Bo Berg", "Berg AB", true, 7));
    assert!(f.contact("cid@example.com").await.unwrap().book_id.is_none());

    // A change from Rave: only what changed is written, with the card's etag.
    let mut want = vcard::Fields { name: "Anna Berg".into(), emails: vec![Entry::new("anna@work.example", &["work"])], phones: vec![Entry::new("+46 70 1", &["cell"]), Entry::new("+46 8 2", &["work", "fax"])], ..Default::default() };
    let after = f.svc.update_contact(USER, &anna.id, &want).await.unwrap();
    assert_eq!((after.id.as_str(), after.name.as_str()), (anna.id.as_str(), "Anna Berg"));
    assert_eq!(after.phones, want.phones);
    {
        let s = fake.lock().unwrap();
        assert_eq!(s.writes.last().unwrap(), &("PUT".to_string(), "anna.vcf".to_string(), Some("\"1\"".to_string()), None));
        let data = &s.cards["anna.vcf"].data;
        assert!(data.contains("PHOTO;ENCODING=b;TYPE=JPEG:AAAA") && data.contains("X-CUSTOM:kept") && data.contains("FN:Anna Berg"));
        assert!(!data.contains("anna@home.example"));
        assert!(data.contains("TEL;TYPE=CELL:+46 70 1\r\nTEL;TYPE=WORK,FAX:+46 8 2\r\n"), "{data}");
    }

    // Changed elsewhere meanwhile: 412, the fresh copy fetched, the change applied to it.
    // Only what the user changed (the note) is written on it: a phone
    // number and a company added elsewhere stay.
    {
        let mut s = fake.lock().unwrap();
        let theirs = s.cards["anna.vcf"].data.replace("X-CUSTOM:kept", "X-CUSTOM:theirs").replace("END:VCARD", "TEL;TYPE=HOME:+46 8 7\r\nORG:Theirs AB\r\nEND:VCARD");
        s.change_before_put = Some(theirs);
    }
    want.notes = "VIP".into();
    let after = f.svc.update_contact(USER, &anna.id, &want).await.unwrap();
    assert_eq!((after.notes.as_str(), after.company.as_str()), ("VIP", "Theirs AB"));
    assert_eq!(after.phones.len(), 3, "{:?}", after.phones);
    {
        let s = fake.lock().unwrap();
        let puts: Vec<_> = s.writes.iter().filter(|w| w.0 == "PUT").collect();
        assert_eq!(puts.len(), 3, "one refused, one retried");
        let data = &s.cards["anna.vcf"].data;
        assert!(data.contains("X-CUSTOM:theirs") && data.contains("NOTE:VIP"), "{data}");
        assert!(data.contains("TEL;TYPE=HOME:+46 8 7") && data.contains("ORG:Theirs AB") && data.contains("TEL;TYPE=WORK,FAX:+46 8 2"), "{data}");
    }

    // A new contact in the book.
    let new = vcard::Fields { name: "Dag Ek".into(), emails: vec!["dag@example.com".into()], ..Default::default() };
    let book = f.view().await.books[0].id;
    let dag = f.svc.create_contact(USER, book, &new).await.unwrap();
    assert_eq!((dag.book_id, dag.email.as_str(), dag.source.as_str()), (Some(book), "dag@example.com", "carddav"));
    {
        let s = fake.lock().unwrap();
        let w = s.writes.last().unwrap();
        assert!(w.0 == "PUT" && w.1.ends_with(".vcf") && w.3.as_deref() == Some("*"));
        assert!(s.cards[&w.1].data.contains("FN:Dag Ek"));
    }

    // Deleted from Rave: gone on the server too.
    f.svc.delete_contact(USER, &dag.id).await.unwrap();
    assert!(f.contact("dag@example.com").await.is_none());
    assert_eq!(fake.lock().unwrap().cards.len(), 3);

    // Deleted on the server: the contact made from it goes, a taken-over one stays Rave's.
    {
        let mut s = fake.lock().unwrap();
        s.cards.remove("anna.vcf");
        s.cards.remove("bo.vcf");
        s.ctag += 1;
    }
    f.sync().await;
    assert!(f.contact("anna@work.example").await.is_none());
    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!((bo.id.as_str(), bo.book_id), ("mine-bo", None));
    assert_eq!(f.contacts().await.len(), 3);
}

#[tokio::test]
async fn turning_contacts_off_forgets_the_books_only() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.save_local(local("mine-bo", "bo@example.com", "Bo")).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    assert_eq!(f.contacts().await.len(), 3);

    f.svc.set_contacts(USER, f.id, false).await.unwrap();
    let v = f.view().await;
    assert!(!v.enabled && v.books.is_empty() && v.status.is_none());
    let left = f.contacts().await;
    assert_eq!(left.iter().map(|c| (c.id.as_str(), c.book_id)).collect::<Vec<_>>(), [("mine-bo", None)]);
    assert_eq!(fake.lock().unwrap().cards.len(), 3, "nothing changed on the server");
    assert!(fake.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn read_only_books_refuse_writes_and_removing_the_account_forgets_its_contacts() {
    let (base, fake) = serve().await;
    fake.lock().unwrap().writable = false;
    let f = fixture(&base).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    let anna = f.contact("anna@work.example").await.unwrap();
    let want = vcard::Fields { name: "X".into(), emails: vec!["anna@work.example".into()], ..Default::default() };
    assert_eq!(f.svc.update_contact(USER, &anna.id, &want).await.unwrap_err(), edit::EditError::ReadOnly);
    let book = f.view().await.books[0].id;
    assert_eq!(f.svc.create_contact(USER, book, &want).await.unwrap_err(), edit::EditError::ReadOnly);
    assert!(fake.lock().unwrap().writes.is_empty());
    let books = db::pool::with_user_db(&f.pool, USER, contacts::contact_books).await.unwrap();
    assert_eq!(books.iter().map(|b| (b.name.as_str(), b.account.as_str(), b.can_write)).collect::<Vec<_>>(), [("Contacts", "Server", false)]);

    let id = f.id;
    db::pool::with_user_db(&f.pool, USER, move |c| delete(c, id)).await.unwrap();
    assert!(f.contacts().await.is_empty());
}

#[tokio::test]
async fn an_account_for_contacts_only_and_the_calendars_switch() {
    let (base, fake) = serve().await;
    let f = fixture_with(&base, false, true).await;
    let id = f.id;
    let account = db::pool::with_user_db(&f.pool, USER, move |c| get(c, id)).await.unwrap().unwrap();
    assert!(!account.calendars_enabled && account.calendars.is_empty() && account.contacts.enabled);
    // No calendar was looked for.
    f.sync().await;
    assert_eq!(f.contacts().await.len(), 3);
    let account = db::pool::with_user_db(&f.pool, USER, move |c| get(c, id)).await.unwrap().unwrap();
    assert_eq!((account.status.as_str(), account.contacts.status.as_deref()), ("ok", Some("ok")));

    // The last part on stays on.
    assert_eq!(f.svc.set_contacts(USER, id, false).await.unwrap_err(), contacts::EnableError::LastService);

    // Calendars on: found then, synced with the contacts.
    f.svc.set_calendars(USER, id, true).await.unwrap();
    let account = db::pool::with_user_db(&f.pool, USER, move |c| get(c, id)).await.unwrap().unwrap();
    assert!(account.calendars_enabled);
    assert_eq!(account.calendars.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Work"]);
    f.sync().await;

    // Contacts off, then calendars may not go too; calendars off with contacts on forgets them.
    f.svc.set_calendars(USER, id, false).await.unwrap();
    let account = db::pool::with_user_db(&f.pool, USER, move |c| get(c, id)).await.unwrap().unwrap();
    assert!(!account.calendars_enabled && account.calendars.is_empty());
    assert_eq!(f.svc.set_contacts(USER, id, false).await.unwrap_err(), contacts::EnableError::LastService);
    f.sync().await;
    assert_eq!(f.contacts().await.len(), 3);
    assert!(fake.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn adding_with_both_fails_when_there_are_no_address_books() {
    let (base, fake) = serve().await;
    fake.lock().unwrap().no_books = true;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    crate::auth::user_data::provision_user_data(&dir, USER).unwrap();
    let pool = Arc::new(db::pool::DbPoolManager::new(dir, 2, Duration::from_secs(600), 10));
    let http = CalendarHttp::new(PrivateHosts::parse("127.0.0.1/32").unwrap()).unwrap();
    let svc = Arc::new(CalDavAccounts::new(http, SecretBox::derive(&[5u8; 32], "calendar-source-secret", false), Arc::clone(&pool)));
    let input = AddInput { url: base, username: LOGIN.into(), password: PASSWORD.into(), name: None, preset: None, refresh_minutes: None, calendars: true, contacts: true };
    match svc.add(USER, input).await {
        Err(AddError::Discovery(f)) => assert_eq!(f.code, codes::NO_CARDDAV),
        other => panic!("{other:?}"),
    }
    assert!(db::pool::with_user_db(&pool, USER, list).await.unwrap().is_empty(), "nothing saved");
}

#[tokio::test]
async fn photos_from_cards_by_contact_and_address_and_read_for_contacts_synced_before() {
    use base64::Engine;
    let png = [&[0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], &[7u8; 30][..]].concat();
    let with_photo = BO.replace("ORG:Berg AB\r\n", &format!("ORG:Berg AB\r\nEMAIL:bo@home.example\r\nPHOTO;ENCODING=b;TYPE=PNG:{}\r\n", base64::engine::general_purpose::STANDARD.encode(&png)));
    let (base, fake) = serve().await;
    fake.lock().unwrap().put("bo.vcf", &with_photo);
    let f = fixture(&base).await;
    f.save_local(local("mine-bo", "bo@example.com", "Bo")).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;

    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!(bo.photo.len(), 16);
    assert_eq!(f.contact("anna@work.example").await.unwrap().photo, "", "not an image: no photo");
    let photo = db::pool::with_user_db(&f.pool, USER, |c| contacts::contact_photo(c, "mine-bo")).await.unwrap().unwrap();
    assert_eq!((photo.mime, photo.data), ("image/png", png));
    let by_address = db::pool::with_user_db(&f.pool, USER, crate::db::contacts::photos_by_address).await.unwrap();
    assert_eq!(by_address, [("bo@example.com".to_string(), "mine-bo".to_string(), bo.photo.clone()), ("bo@home.example".to_string(), "mine-bo".to_string(), bo.photo.clone())]);

    // Synced by an older Rave (no photos, kinds or postal addresses read):
    // read again from the stored cards at the next sync.
    let anna = f.contact("anna@work.example").await.unwrap();
    db::pool::with_user_db(&f.pool, USER, |c| {
        c.execute("UPDATE contacts SET photo = NULL, phones = '[\"+46 70 1\"]', email_kind = '{}', card_read = 0", []).map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    let writes = fake.lock().unwrap().writes.len();
    f.sync().await;
    assert_eq!(fake.lock().unwrap().writes.len(), writes, "nothing written to the server");
    assert_eq!(f.contact("bo@example.com").await.unwrap().photo, bo.photo);
    let again = f.contact("anna@work.example").await.unwrap();
    assert_eq!((again.id, again.photo.as_str(), again.phones, again.email_kind), (anna.id, "", anna.phones, anna.email_kind));
    let card_read: Vec<i64> = db::pool::with_user_db(&f.pool, USER, |c| {
        let mut st = c.prepare("SELECT card_read FROM contacts WHERE book_id IS NOT NULL").map_err(|e| e.to_string())?;
        st.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?.collect::<Result<_, _>>().map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    assert!(card_read.iter().all(|r| *r == contacts::CARD_READ), "{card_read:?}");

    // Rave's own again: no photo.
    f.svc.set_contacts(USER, f.id, false).await.unwrap();
    assert_eq!(f.contact("bo@example.com").await.unwrap().photo, "");
}

#[tokio::test]
async fn an_address_book_off_forgets_its_contacts_and_on_brings_them_back() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.save_local(local("mine-bo", "bo@example.com", "Bo")).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    let book = f.view().await.books[0].id;
    assert_eq!(f.contacts().await.len(), 3);

    let id = f.id;
    assert!(db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id, book, false)).await.unwrap());
    let v = f.view().await;
    assert_eq!((v.books.len(), v.books[0].enabled, v.books[0].contacts), (1, false, 0), "listed, off");
    let left = f.contacts().await;
    assert_eq!(left.iter().map(|c| (c.id.as_str(), c.book_id)).collect::<Vec<_>>(), [("mine-bo", None)], "Rave's own stays");
    assert!(db::pool::with_user_db(&f.pool, USER, contacts::contact_books).await.unwrap().is_empty(), "not offered for new contacts");
    f.sync().await;
    assert_eq!(f.contacts().await.len(), 1, "an off book is not synced");
    assert!(!f.view().await.books[0].enabled, "and stays off");
    assert!(fake.lock().unwrap().writes.is_empty(), "nothing changed on the server");
    // A new contact cannot go into it, and a batch fetched before it was
    // switched off is not stored.
    let want = vcard::Fields { name: "Eve".into(), emails: vec!["eve@example.com".into()], ..Default::default() };
    assert_eq!(f.svc.create_contact(USER, book, &want).await.unwrap_err(), edit::EditError::NotFound);
    let batch = BookBatch {
        upserts: vec![("/addressbooks/alex/contacts/bo.vcf".into(), "/addressbooks/alex/contacts/bo.vcf".into(), Some("\"9\"".into()), BO.into())],
        deletes: vec![],
        keep_only: None,
        sync_token: None,
        ctag: None,
    };
    db::pool::with_user_db(&f.pool, USER, move |c| store_book_batch(c, id, book, &batch)).await.unwrap();
    assert_eq!(f.contacts().await.len(), 1, "not stored");
    // Nor a card written from Rave meanwhile.
    let url = url::Url::parse(&format!("{base}addressbooks/alex/contacts/bo.vcf")).unwrap();
    let t = CardTarget { book, source: id, href: "/addressbooks/alex/contacts/bo.vcf".into(), url };
    assert_eq!(f.svc.store_card(USER, &t, Some("\"9\""), BO).await.unwrap_err(), edit::EditError::NotFound);
    assert_eq!(f.contacts().await.len(), 1, "not stored");

    assert!(db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id, book, true)).await.unwrap());
    f.sync().await;
    assert_eq!(f.contacts().await.len(), 3);
    assert_eq!(f.contact("bo@example.com").await.unwrap().book_id, Some(book));
    // Another account's book: not found.
    assert!(!db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id + 1, book, false)).await.unwrap());
}

#[tokio::test]
async fn a_contact_of_raves_own_gets_its_fields_back_when_the_card_lets_go() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    let mut own = local("mine-bo", "Bo@example.com", "Bo");
    own.notes = "Met at the fair".into();
    own.phones = vec![Entry::new("+46 8 9", &["home"])];
    own.birthday = "--04-12".into();
    f.save_local(own).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    // It keeps its own spelling of the address.
    assert!(f.contact("bo@example.com").await.is_none());
    let bo = f.contact("Bo@example.com").await.unwrap();
    assert_eq!((bo.id.as_str(), bo.name.as_str(), bo.notes.as_str(), bo.phones.len()), ("mine-bo", "Bo Berg", "", 0), "the card's while linked");

    // The address book switched off: Rave's own fields are back.
    let (id, book) = (f.id, f.view().await.books[0].id);
    db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id, book, false)).await.unwrap();
    let back = f.contact("Bo@example.com").await.unwrap();
    assert_eq!(
        (back.id.as_str(), back.name.as_str(), back.notes.as_str(), back.company.as_str(), back.birthday.as_str(), back.book_id, back.is_favorite),
        ("mine-bo", "Bo", "Met at the fair", "", "--04-12", None, true)
    );
    assert_eq!(back.phones, [Entry::new("+46 8 9", &["home"])]);

    // Linked again, then the card deleted on the server: back again.
    db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id, book, true)).await.unwrap();
    f.sync().await;
    assert_eq!(f.contact("Bo@example.com").await.unwrap().name, "Bo Berg");
    fake.lock().unwrap().cards.remove("bo.vcf");
    fake.lock().unwrap().ctag += 1;
    f.sync().await;
    let back = f.contact("Bo@example.com").await.unwrap();
    assert_eq!((back.name.as_str(), back.notes.as_str(), back.book_id), ("Bo", "Met at the fair", None));

    // And when the account's contacts are turned off.
    fake.lock().unwrap().put("bo.vcf", BO);
    f.sync().await;
    assert_eq!(f.contact("Bo@example.com").await.unwrap().name, "Bo Berg");
    f.svc.set_contacts(USER, f.id, false).await.unwrap();
    assert_eq!(f.contact("Bo@example.com").await.unwrap().notes, "Met at the fair");
}

#[tokio::test]
async fn a_read_only_book_does_not_take_over_a_contact_of_raves_own() {
    let (base, fake) = serve().await;
    fake.lock().unwrap().writable = false;
    let f = fixture(&base).await;
    f.save_local(local("mine-bo", "bo@example.com", "Bo")).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!((bo.name.as_str(), bo.book_id), ("Bo", None), "stays editable");
    assert!(f.contact("anna@work.example").await.unwrap().book_id.is_some());
}

/// Rave's own Bo as the user had it: private notes, a phone, a birthday.
fn own_bo() -> Contact {
    let mut own = local("mine-bo", "bo@example.com", "Bo");
    own.notes = "Owes me a beer".into();
    own.phones = vec![Entry::new("+46 8 9", &["home"])];
    own.birthday = "--04-12".into();
    own
}

/// The fields of a contact that are the user's (not its counts or dates).
fn own_view(c: &Contact) -> String {
    format!("{:?}", (&c.id, &c.email, &c.name, &c.notes, &c.phones, &c.emails, &c.company, &c.birthday, c.book_id, c.is_favorite, &c.photo))
}

#[tokio::test]
async fn a_card_that_changes_its_address_lets_go_of_a_contact_of_raves_own_at_once() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.save_local(own_bo()).await;
    let before = own_view(&f.contact("bo@example.com").await.unwrap());
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    // 1. The card takes Bo over.
    f.sync().await;
    assert_eq!(f.contact("bo@example.com").await.unwrap().name, "Bo Berg");

    // 2. The card's address changes: Bo is Rave's own again at once, with
    // its own address; the card has a contact of its own.
    fake.lock().unwrap().put("bo.vcf", &BO.replace("bo@example.com", "evil@elsewhere.example"));
    f.sync().await;
    assert_eq!(own_view(&f.contact("bo@example.com").await.unwrap()), before);
    let card = f.contact("evil@elsewhere.example").await.unwrap();
    assert_ne!(card.id, "mine-bo");
    assert_eq!((card.source.as_str(), card.notes.as_str(), card.book_id.is_some()), ("carddav", "", true));

    // 3. A second card claims Bo's address: it takes Bo over, as any card would.
    fake.lock().unwrap().put("bo2.vcf", &BO.replace("UID:bo", "UID:bo2").replace("FN:Bo Berg", "FN:Bo Two"));
    f.sync().await;
    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!((bo.id.as_str(), bo.name.as_str()), ("mine-bo", "Bo Two"));

    // 4. Both cards deleted: Bo as it was before any card, nothing on the
    // other address.
    {
        let mut s = fake.lock().unwrap();
        s.cards.remove("bo.vcf");
        s.cards.remove("bo2.vcf");
        s.ctag += 1;
    }
    f.sync().await;
    assert_eq!(own_view(&f.contact("bo@example.com").await.unwrap()), before);
    assert!(f.contact("evil@elsewhere.example").await.is_none());
    assert_eq!(f.contacts().await.iter().map(|c| c.email.as_str()).collect::<Vec<_>>(), ["", "anna@work.example", "bo@example.com"]);
}

#[tokio::test]
async fn a_contact_linked_before_the_rule_gets_its_own_address_back() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.save_local(own_bo()).await;
    let before = own_view(&f.contact("bo@example.com").await.unwrap());
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    // As an earlier Rave left it: Bo followed its card to another address,
    // and a second card's contact has Bo's own.
    fake.lock().unwrap().put("bo2.vcf", &BO.replace("UID:bo", "UID:bo2").replace("FN:Bo Berg", "FN:Bo Two").replace("bo@example.com", "bo2@example.com"));
    f.sync().await;
    let book = f.view().await.books[0].id;
    db::pool::with_user_db(&f.pool, USER, |c| {
        c.execute("UPDATE contacts SET email = 'evil@elsewhere.example' WHERE id = 'mine-bo'", []).map_err(|e| e.to_string())?;
        c.execute("UPDATE contacts SET email = 'bo@example.com' WHERE email = 'bo2@example.com'", []).map_err(|e| e.to_string())?;
        c.execute("UPDATE card_objects SET raw = replace(raw, 'bo2@example.com', 'bo@example.com') WHERE href LIKE '%bo2.vcf'", []).map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    // The card Bo followed is gone: Bo has its own address back; the second
    // card's contact gives way and that card takes Bo over.
    db::pool::with_user_db(&f.pool, USER, move |c| drop_card(c, book, "/addressbooks/alex/contacts/bo.vcf")).await.unwrap();
    assert!(f.contact("evil@elsewhere.example").await.is_none());
    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!((bo.id.as_str(), bo.name.as_str(), bo.book_id), ("mine-bo", "Bo Two", Some(book)));
    f.svc.set_contacts(USER, f.id, false).await.unwrap();
    assert_eq!(own_view(&f.contact("bo@example.com").await.unwrap()), before);
}

#[tokio::test]
async fn changes_made_in_rave_while_linked_stay_when_the_card_lets_go() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.save_local(own_bo()).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    let bo = f.contact("bo@example.com").await.unwrap();
    // The user renames Bo, adds a phone, writes a note; company and the
    // card's second address untouched.
    fake.lock().unwrap().put("bo.vcf", &BO.replace("ORG:Berg AB\r\n", "ORG:Berg AB\r\nEMAIL:bo@work.example\r\nTEL:+46 70 0\r\n"));
    f.sync().await;
    let want = vcard::Fields {
        name: "Bo Bergman".into(),
        emails: vec!["bo@example.com".into(), "bo@work.example".into()],
        phones: vec!["+46 70 5".into()],
        company: "Berg AB".into(),
        notes: "Moved to Lund".into(),
        ..Default::default()
    };
    let after = f.svc.update_contact(USER, &bo.id, &want).await.unwrap();
    assert_eq!((after.id.as_str(), after.name.as_str(), after.notes.as_str()), ("mine-bo", "Bo Bergman", "Moved to Lund"));
    assert!(fake.lock().unwrap().cards["bo.vcf"].data.contains("FN:Bo Bergman"));

    // The card lets go: what the user saw last, with Bo's own address and
    // phone; nothing the card brought (company, its address, its phone).
    let (id, book) = (f.id, f.view().await.books[0].id);
    db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id, book, false)).await.unwrap();
    let back = f.contact("bo@example.com").await.unwrap();
    assert_eq!((back.name.as_str(), back.notes.as_str(), back.company.as_str(), back.birthday.as_str(), back.book_id), ("Bo Bergman", "Moved to Lund", "", "--04-12", None));
    assert_eq!(back.phones, [Entry::new("+46 8 9", &["home"]), Entry::from("+46 70 5")]);
    assert!(back.emails.is_empty());

    // Changing the address in Rave lets go too: Bo keeps the other changes
    // made with it, the card goes on as a contact of its own.
    db::pool::with_user_db(&f.pool, USER, move |c| contacts::set_book(c, id, book, true)).await.unwrap();
    f.sync().await;
    let bo = f.contact("bo@example.com").await.unwrap();
    assert_eq!(bo.book_id, Some(book));
    let mut want = want;
    want.emails = vec!["bo@new.example".into()];
    want.notes = "New note".into();
    let after = f.svc.update_contact(USER, &bo.id, &want).await.unwrap();
    assert_ne!(after.id, "mine-bo");
    assert_eq!(after.email, "bo@new.example");
    let back = f.contact("bo@example.com").await.unwrap();
    assert_eq!((back.id.as_str(), back.notes.as_str(), back.book_id), ("mine-bo", "New note", None));
}

// ---------------------------------------------------------------------------
// Matching cards to contacts, on the database alone
// ---------------------------------------------------------------------------

/// A migrated database with one address book (CardDAV, or Google's when
/// `google`), writable unless `read_only`.
fn book_db(google: bool, read_only: bool) -> (rusqlite::Connection, i64) {
    let conn = db::pool::open_test_db();
    conn.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
    let (source, gid): (Option<i64>, Option<i64>) = if google { (None, Some(1)) } else { (Some(1), None) };
    conn.execute(
        "INSERT INTO card_books (source_id, google_id, remote_id, name, can_write) VALUES (?1, ?2, 'book', 'Book', ?3)",
        rusqlite::params![source, gid, !read_only as i64],
    )
    .unwrap();
    let book = conn.last_insert_rowid();
    (conn, book)
}

fn own_at(id: &str, email: &str, created: &str) -> Contact {
    Contact { created_at: created.into(), ..local(id, email, id) }
}

fn card(uid: &str, emails: &[&str]) -> String {
    let mails: String = emails.iter().map(|e| format!("EMAIL:{e}\r\n")).collect();
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Card {uid}\r\n{mails}END:VCARD\r\n")
}

fn apply(conn: &rusqlite::Connection, book: i64, uid: &str, emails: &[&str]) {
    let raw = card(uid, emails);
    conn.execute(
        "INSERT INTO card_objects (book_id, href, url_path, raw) VALUES (?1, ?2, ?2, ?3) ON CONFLICT (book_id, href) DO UPDATE SET raw = excluded.raw",
        rusqlite::params![book, uid, raw],
    )
    .unwrap();
    apply_card(conn, book, uid, vcard::parse(&raw).as_ref()).unwrap();
}

fn by_id(conn: &rusqlite::Connection, id: &str) -> Option<Contact> {
    crate::db::contacts::get_contact(conn, id).unwrap()
}

fn all_emails(conn: &rusqlite::Connection) -> Vec<String> {
    let mut v: Vec<String> = crate::db::contacts::list_contacts(conn, None, 100, 0).unwrap().into_iter().map(|c| c.email).collect();
    v.sort();
    v
}

#[test]
fn a_card_takes_over_the_very_address_or_the_oldest_and_keeps_its_spelling_never_deleting_a_twin() {
    let (conn, book) = book_db(false, false);
    crate::db::contacts::upsert_contact(&conn, &own_at("lower", "bo@example.com", "2020-01-01 00:00:00")).unwrap();
    crate::db::contacts::upsert_contact(&conn, &own_at("mixed", "Bo@Example.com", "2021-01-01 00:00:00")).unwrap();
    // The very address: that contact, the other untouched.
    apply(&conn, book, "c1", &["Bo@Example.com"]);
    let mixed = by_id(&conn, "mixed").unwrap();
    assert_eq!((mixed.book_id, mixed.email.as_str()), (Some(book), "Bo@Example.com"));
    let lower = by_id(&conn, "lower").unwrap();
    assert_eq!((lower.book_id, lower.email.as_str(), lower.name.as_str()), (None, "bo@example.com", "lower"));
    // Neither spelling: the oldest, which keeps its own spelling.
    apply(&conn, book, "c2", &["BO@EXAMPLE.COM"]);
    let lower = by_id(&conn, "lower").unwrap();
    assert_eq!((lower.book_id, lower.email.as_str(), lower.name.as_str()), (Some(book), "bo@example.com", "Card c2"));
    assert_eq!(all_emails(&conn), ["Bo@Example.com", "bo@example.com"]);
    // Read again: the same.
    apply(&conn, book, "c1", &["Bo@Example.com"]);
    apply(&conn, book, "c2", &["BO@EXAMPLE.COM"]);
    assert_eq!((by_id(&conn, "lower").unwrap().card_href.as_deref(), by_id(&conn, "mixed").unwrap().card_href.as_deref()), (Some("c2"), Some("c1")));
}

#[test]
fn a_cards_address_changing_to_the_case_of_a_contact_of_raves_own_does_not_delete_that_contact() {
    for read_only in [false, true] {
        let (conn, book) = book_db(false, read_only);
        apply(&conn, book, "c1", &["bo@example.com"]);
        let card_contact = contact_of_card(&conn, book, "c1").unwrap().unwrap();
        crate::db::contacts::upsert_contact(&conn, &own_at("own", "Bo@Example.com", "2021-01-01 00:00:00")).unwrap();
        apply(&conn, book, "c1", &["Bo@Example.com"]);
        let own = by_id(&conn, "own").expect("the contact of Rave's own stays");
        assert!(own.is_favorite && own.contact_count == 7);
        if read_only {
            assert_eq!(own.book_id, None);
            assert_eq!(by_id(&conn, &card_contact.id).unwrap().email, "bo@example.com", "keeps its address");
        } else {
            assert_eq!((own.book_id, own.email.as_str()), (Some(book), "Bo@Example.com"), "taken over");
            assert!(by_id(&conn, &card_contact.id).is_none(), "the card's old contact made way");
        }
    }
}

#[test]
fn a_contact_that_cannot_get_its_address_back_is_folded_into_the_one_that_has_it() {
    let (conn, book) = book_db(false, false);
    apply(&conn, book, "c1", &["evil@elsewhere.example"]);
    // As an earlier Rave left it: "a" followed its card to the card's
    // address; its own (bo@) is another contact of Rave's own's now.
    let mut a = contact_of_card(&conn, book, "c1").unwrap().unwrap();
    a.is_favorite = true;
    a.contact_count = 9;
    a.source = "manual".into();
    crate::db::contacts::upsert_contact(&conn, &a).unwrap();
    let snapshot = OwnFields {
        name: "Bo".into(),
        email: "bo@example.com".into(),
        email_kind: Default::default(),
        emails: vec![Entry::from("bo@home.example")],
        phones: vec![Entry::from("+46 8 9")],
        company: String::new(),
        notes: "Owes me a beer".into(),
        birthday: String::new(),
        addresses: vec![],
    };
    conn.execute("UPDATE contacts SET local_fields = ?2, card_read = 1 WHERE id = ?1", rusqlite::params![a.id, serde_json::to_string(&snapshot).unwrap()]).unwrap();
    let mut b = own_at("b", "bo@example.com", "2022-01-01 00:00:00");
    (b.name, b.is_favorite, b.contact_count, b.company) = ("Bo B".into(), false, 2, "Berg AB".into());
    crate::db::contacts::upsert_contact(&conn, &b).unwrap();
    conn.execute("INSERT INTO contact_groups (id, name) VALUES ('g1', 'Friends')", []).unwrap();
    conn.execute("INSERT INTO contact_group_members (group_id, contact_id) VALUES ('g1', ?1)", [&a.id]).unwrap();

    // The CARD_READ repair reads the card again: "a" is let go.
    reread_book(&conn, book).unwrap();
    assert!(by_id(&conn, &a.id).is_none(), "folded, not kept with the card's address");
    let b = by_id(&conn, "b").unwrap();
    assert_eq!((b.name.as_str(), b.company.as_str(), b.notes.as_str()), ("Bo B", "Berg AB", "Owes me a beer"), "only what b lacked");
    assert_eq!((b.is_favorite, b.contact_count), (true, 9));
    assert_eq!((b.phones.clone(), b.emails.clone()), (vec![Entry::from("+46 8 9")], vec![Entry::from("bo@home.example")]));
    let groups: i64 = conn.query_row("SELECT COUNT(*) FROM contact_group_members WHERE contact_id = 'b' AND group_id = 'g1'", [], |r| r.get(0)).unwrap();
    assert_eq!(groups, 1);
    // The card goes on with a contact of its own.
    assert!(contact_of_card(&conn, book, "c1").unwrap().is_some_and(|c| c.email == "evil@elsewhere.example"));
}

#[test]
fn a_google_person_whose_first_address_another_person_has_goes_by_its_next_one() {
    let (conn, book) = book_db(true, false);
    apply(&conn, book, "p1", &["shared@example.com"]);
    apply(&conn, book, "p2", &["shared@example.com", "second@example.com"]);
    let p2 = contact_of_card(&conn, book, "p2").unwrap().expect("a contact of its own");
    assert_eq!((p2.email.as_str(), crate::db::contacts::values(&p2.emails)), ("second@example.com", vec!["shared@example.com"]));
    // Read again: the same contact, the same address.
    apply(&conn, book, "p2", &["shared@example.com", "second@example.com"]);
    let again = contact_of_card(&conn, book, "p2").unwrap().unwrap();
    assert_eq!((again.id, again.email, again.emails.len()), (p2.id, "second@example.com".to_string(), 1));
    assert_eq!(contact_of_card(&conn, book, "p1").unwrap().unwrap().email, "shared@example.com");
    // A new person is refused before it is written when every address is a book contact's.
    let f = |m: &[&str]| Fields { emails: m.iter().map(|e| Entry::from(*e)).collect(), ..Fields::default() };
    assert!(!would_get_contact(&conn, book, &f(&["SHARED@example.com", "second@example.com"])).unwrap());
    assert!(would_get_contact(&conn, book, &f(&["shared@example.com", "third@example.com"])).unwrap());

    // CardDAV's go by their first address.
    let (conn, book) = book_db(false, false);
    apply(&conn, book, "c1", &["shared@example.com"]);
    apply(&conn, book, "c2", &["shared@example.com", "second@example.com"]);
    assert!(contact_of_card(&conn, book, "c2").unwrap().is_none());
    assert!(!would_get_contact(&conn, book, &f(&["shared@example.com", "third@example.com"])).unwrap());
    crate::db::contacts::upsert_contact(&conn, &own_at("own", "mine@example.com", "2020-01-01 00:00:00")).unwrap();
    assert!(would_get_contact(&conn, book, &f(&["Mine@example.com"])).unwrap(), "a contact of Rave's own is taken over");
}

// ---------------------------------------------------------------------------
// Cards without an address
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_card_without_an_address_is_a_contact_written_back_both_ways() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    let book = f.view().await.books[0].id;
    let plumber = f.contacts().await.into_iter().find(|c| c.name == "The Plumber").expect("a contact of its own");
    assert_eq!((plumber.email.as_str(), plumber.book_id, plumber.source.as_str()), ("", Some(book), "carddav"));
    assert_eq!(plumber.phones, [Entry::new("+46 8 555", &[])]);

    // Changed in Rave: written to its card, still without an address.
    let want = vcard::Fields { name: "The Plumber".into(), phones: vec![Entry::new("+46 8 555", &[]), Entry::new("+46 70 9", &["cell"])], company: "Rör AB".into(), ..Default::default() };
    let after = f.svc.update_contact(USER, &plumber.id, &want).await.unwrap();
    assert_eq!((after.id.as_str(), after.email.as_str(), after.company.as_str(), after.phones.len()), (plumber.id.as_str(), "", "Rör AB", 2));
    {
        let s = fake.lock().unwrap();
        let data = &s.cards["plumber.vcf"].data;
        assert!(data.contains("TEL;TYPE=CELL:+46 70 9") && data.contains("ORG:Rör AB") && !data.contains("EMAIL"), "{data}");
    }

    // A new contact without an address in the book, and another one: each its own.
    let painter = vcard::Fields { name: "Painter".into(), phones: vec!["+46 8 666".into()], ..Default::default() };
    let made = f.svc.create_contact(USER, book, &painter).await.unwrap();
    assert_eq!((made.email.as_str(), made.name.as_str(), made.book_id), ("", "Painter", Some(book)));
    let made2 = f.svc.create_contact(USER, book, &painter).await.unwrap();
    assert_ne!(made.id, made2.id);
    assert!(fake.lock().unwrap().cards.values().any(|c| c.data.contains("FN:Painter") && c.data.contains("TEL:+46 8 666")));
    // Nothing to know it by: refused before anything is written.
    let writes = fake.lock().unwrap().writes.len();
    assert!(matches!(f.svc.create_contact(USER, book, &vcard::Fields { notes: "x".into(), ..Default::default() }).await, Err(edit::EditError::Invalid(_))));
    assert_eq!(fake.lock().unwrap().writes.len(), writes);

    // Deleted from Rave: gone on the server too; the other stays.
    f.svc.delete_contact(USER, &made.id).await.unwrap();
    let left: Vec<String> = f.contacts().await.into_iter().filter(|c| c.email.is_empty()).map(|c| c.id).collect();
    assert_eq!(left.len(), 2);
    assert!(!left.contains(&made.id));

    // Deleted on the server: its contact goes at the next sync.
    {
        let mut s = fake.lock().unwrap();
        s.cards.remove("plumber.vcf");
        s.ctag += 1;
    }
    f.sync().await;
    assert!(f.contacts().await.iter().all(|c| c.name != "The Plumber"));
}

fn phone_card(uid: &str, name: &str, emails: &[&str], phone: &str) -> String {
    let mails: String = emails.iter().map(|e| format!("EMAIL:{e}\r\n")).collect();
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\n{mails}TEL:{phone}\r\nEND:VCARD\r\n")
}

fn apply_raw(conn: &rusqlite::Connection, book: i64, uid: &str, raw: &str) {
    conn.execute(
        "INSERT INTO card_objects (book_id, href, url_path, raw) VALUES (?1, ?2, ?2, ?3) ON CONFLICT (book_id, href) DO UPDATE SET raw = excluded.raw",
        rusqlite::params![book, uid, raw],
    )
    .unwrap();
    apply_card(conn, book, uid, vcard::parse(raw).as_ref()).unwrap();
}

#[test]
fn a_card_without_an_address_never_takes_over_or_removes_a_contact() {
    for google in [false, true] {
        let (conn, book) = book_db(google, false);
        // Rave's own without an address, with the very name and phone of the card.
        let own = Contact { phones: vec!["+46 8 555".into()], ..local("own-plumber", "", "The Plumber") };
        crate::db::contacts::upsert_contact(&conn, &own).unwrap();
        crate::db::contacts::upsert_contact(&conn, &local("own-anna", "anna@example.com", "Anna")).unwrap();
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber", &[], "+46 8 555"));
        apply_raw(&conn, book, "p2", &phone_card("p2", "Painter", &[], "+46 8 666"));
        let mine = by_id(&conn, "own-plumber").unwrap();
        assert_eq!((mine.book_id, mine.is_favorite), (None, true), "not taken over");
        let card = contact_of_card(&conn, book, "p1").unwrap().unwrap();
        assert_ne!(card.id, "own-plumber");
        assert_eq!((card.email.as_str(), card.name.as_str()), ("", "The Plumber"));
        assert!(OwnFields::of_contact(&conn, &card.id).unwrap().is_none());
        // Read again: the same contact (found by its card), nothing doubled.
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber", &[], "+46 8 555"));
        assert_eq!(contact_of_card(&conn, book, "p1").unwrap().unwrap().id, card.id);
        assert_eq!(crate::db::contacts::count_contacts(&conn, None).unwrap(), 4);

        // A card that took over a contact of Rave's own and loses its
        // addresses lets go of it (its own fields back) and is a contact of its own.
        apply_raw(&conn, book, "a1", &phone_card("a1", "Anna Card", &["anna@example.com"], "070-1"));
        assert_eq!(by_id(&conn, "own-anna").unwrap().book_id, Some(book));
        apply_raw(&conn, book, "a1", &phone_card("a1", "Anna Card", &[], "070-1"));
        let anna = by_id(&conn, "own-anna").unwrap();
        assert_eq!((anna.book_id, anna.email.as_str(), anna.name.as_str()), (None, "anna@example.com", "Anna"));
        let card = contact_of_card(&conn, book, "a1").unwrap().unwrap();
        assert_eq!((card.email.as_str(), card.name.as_str()), ("", "Anna Card"));
        // The card gone: its contact goes; every other contact without an address stays.
        remove_card(&conn, book, "a1").unwrap();
        remove_card(&conn, book, "p2").unwrap();
        assert!(by_id(&conn, "own-plumber").is_some() && contact_of_card(&conn, book, "p1").unwrap().is_some());
        assert_eq!(crate::db::contacts::count_contacts(&conn, None).unwrap(), 3, "{google}");
    }
}

#[test]
fn groups_and_cards_with_nothing_to_know_them_by_are_no_contacts() {
    let (conn, book) = book_db(false, false);
    apply_raw(&conn, book, "g", "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Family\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:p1\r\nEND:VCARD\r\n");
    apply_raw(&conn, book, "n", "BEGIN:VCARD\r\nVERSION:3.0\r\nNOTE:only a note\r\nEND:VCARD\r\n");
    assert_eq!(crate::db::contacts::count_contacts(&conn, None).unwrap(), 0);
}

#[tokio::test]
async fn cards_stored_without_a_contact_before_the_upgrade_get_one_at_the_next_sync_once() {
    let (base, _fake) = serve().await;
    let f = fixture(&base).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    // As before V106: the card without an address stored, no contact made,
    // and the book not marked yet. Nothing changed on the server since.
    let gone = |f: &Fixture| {
        let pool = Arc::clone(&f.pool);
        async move {
            db::pool::with_user_db(&pool, USER, |c| {
                c.execute("DELETE FROM contacts WHERE email = ''", []).map_err(|e| e.to_string())?;
                Ok(())
            })
            .await
            .unwrap()
        }
    };
    gone(&f).await;
    db::pool::with_user_db(&f.pool, USER, |c| c.execute("DELETE FROM user_meta WHERE key LIKE 'card_book_applied_v106:%'", []).map(|_| ()).map_err(|e| e.to_string())).await.unwrap();
    assert!(f.contacts().await.iter().all(|c| c.name != "The Plumber"));
    f.sync().await;
    assert!(f.contacts().await.iter().any(|c| c.name == "The Plumber" && c.email.is_empty()), "applied from the stored card");
    // Once only: a card still without a contact is not applied at every sync.
    gone(&f).await;
    f.sync().await;
    assert!(f.contacts().await.iter().all(|c| c.name != "The Plumber"));
}

#[test]
fn stored_cards_without_a_contact_are_applied_once_per_book_google_too() {
    for google in [false, true] {
        let (conn, book) = book_db(google, false);
        for (href, raw) in [("p1", phone_card("p1", "The Plumber", &[], "+46 8 555")), ("g", "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Family\r\nKIND:group\r\nEND:VCARD\r\n".to_string())] {
            conn.execute("INSERT INTO card_objects (book_id, href, url_path, raw) VALUES (?1, ?2, ?2, ?3)", rusqlite::params![book, href, raw]).unwrap();
        }
        reread_book(&conn, book).unwrap();
        let c = contact_of_card(&conn, book, "p1").unwrap().expect("applied");
        assert_eq!((c.email.as_str(), c.name.as_str()), ("", "The Plumber"));
        assert!(contact_of_card(&conn, book, "g").unwrap().is_none());
        conn.execute("DELETE FROM contacts", []).unwrap();
        reread_book(&conn, book).unwrap();
        assert_eq!(crate::db::contacts::count_contacts(&conn, None).unwrap(), 0, "not applied again ({google})");
    }
}

#[test]
fn a_book_switched_off_and_on_keeps_its_contacts_ids_and_so_their_chat_links() {
    for google in [false, true] {
        let (conn, book) = book_db(google, false);
        apply(&conn, book, "c1", &["anna@example.com"]);
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber", &[], "+46 8 555"));
        let anna = contact_of_card(&conn, book, "c1").unwrap().unwrap();
        let plumber = contact_of_card(&conn, book, "p1").unwrap().unwrap();
        assert!(crate::db::chat_links::set(&conn, "@anna:example.org", &anna.id, 1).unwrap());
        assert!(crate::db::chat_links::set(&conn, "@plumber:example.org", &plumber.id, 1).unwrap());

        // Off: the contacts go, and their links are not listed meanwhile.
        forget_cards(&conn, book).unwrap();
        assert!(contact_of_card(&conn, book, "c1").unwrap().is_none());
        assert!(crate::db::chat_links::list(&conn).unwrap().is_empty());
        // On again (the next sync brings the cards back): the same ids, the links back.
        apply(&conn, book, "c1", &["anna@example.com"]);
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber", &[], "+46 8 555"));
        assert_eq!(contact_of_card(&conn, book, "c1").unwrap().unwrap().id, anna.id, "{google}");
        assert_eq!(contact_of_card(&conn, book, "p1").unwrap().unwrap().id, plumber.id);
        let links: Vec<(String, String)> = crate::db::chat_links::list(&conn).unwrap().into_iter().map(|l| (l.user_id, l.contact_id)).collect();
        assert_eq!(links, [("@anna:example.org".to_string(), anna.id.clone()), ("@plumber:example.org".to_string(), plumber.id.clone())]);

        // A card deleted at its server and made again (same href): the same id too.
        remove_card(&conn, book, "c1").unwrap();
        apply(&conn, book, "c1", &["anna@example.com"]);
        assert_eq!(contact_of_card(&conn, book, "c1").unwrap().unwrap().id, anna.id);
    }
}

#[test]
fn a_book_made_again_for_the_same_account_gives_its_cards_their_old_ids() {
    // Google's contacts switched off (the book row goes) and on (a new row).
    let (conn, book) = book_db(true, false);
    apply(&conn, book, "people/c1", &["bo@example.com"]);
    let bo = contact_of_card(&conn, book, "people/c1").unwrap().unwrap();
    detach_book(&conn, book, false, "google").unwrap();
    assert!(by_id(&conn, &bo.id).is_none());
    conn.execute("INSERT INTO card_books (google_id, remote_id, name, can_write) VALUES (1, 'book', 'Book', 1)", []).unwrap();
    let again = conn.last_insert_rowid();
    assert_ne!(again, book);
    apply(&conn, again, "people/c1", &["bo@example.com"]);
    assert_eq!(contact_of_card(&conn, again, "people/c1").unwrap().unwrap().id, bo.id);
    // Another account's card with that href is not that contact.
    conn.execute("INSERT INTO card_books (google_id, remote_id, name, can_write) VALUES (2, 'book', 'Other', 1)", []).unwrap();
    let other = conn.last_insert_rowid();
    detach_book(&conn, again, false, "google").unwrap();
    apply(&conn, other, "people/c1", &["bo@example.org"]);
    assert_ne!(contact_of_card(&conn, other, "people/c1").unwrap().unwrap().id, bo.id);
}

#[test]
fn a_star_in_rave_on_a_cards_contact_survives_syncs_and_the_book_off_and_on() {
    // CardDAV has no favourite of its own: the star is Rave's, read-only books too.
    for read_only in [false, true] {
        let (conn, book) = book_db(false, read_only);
        apply(&conn, book, "c1", &["anna@example.com"]);
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber", &[], "+46 8 555"));
        let star = |href: &str| conn.execute("UPDATE contacts SET is_favorite = 1 WHERE book_id = ?1 AND card_href = ?2", rusqlite::params![book, href]).unwrap();
        star("c1");
        star("p1");
        let starred = |href: &str| contact_of_card(&conn, book, href).unwrap().unwrap().is_favorite;
        // The card changed at its server and read again.
        let raw = card("c1", &["anna@example.com"]).replace("FN:Card c1", "FN:Anna");
        apply_raw(&conn, book, "c1", &raw);
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber AB", &[], "+46 8 555"));
        assert!(starred("c1") && starred("p1"), "read_only {read_only}");
        // Switched off and on: starred again.
        forget_cards(&conn, book).unwrap();
        apply_raw(&conn, book, "c1", &raw);
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber AB", &[], "+46 8 555"));
        assert!(starred("c1") && starred("p1"), "read_only {read_only}");
        // An unstarred one stays unstarred.
        conn.execute("UPDATE contacts SET is_favorite = 0 WHERE book_id = ?1 AND card_href = 'p1'", [book]).unwrap();
        remove_card(&conn, book, "p1").unwrap();
        apply_raw(&conn, book, "p1", &phone_card("p1", "The Plumber AB", &[], "+46 8 555"));
        assert!(!starred("p1"));
    }
}

#[tokio::test]
async fn contacts_linked_across_books_write_nothing_to_the_server_and_stay_linked_through_syncs() {
    let (base, fake) = serve().await;
    let f = fixture(&base).await;
    f.svc.set_contacts(USER, f.id, true).await.unwrap();
    f.sync().await;
    let anna = f.contact("anna@work.example").await.unwrap();
    // Anna in a Google account too: another address, the same number.
    let google = db::pool::with_user_db(&f.pool, USER, |conn| {
        // No Google account behind it: the book alone, as a synced one is stored.
        conn.execute_batch("PRAGMA foreign_keys=OFF;").map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO card_books (google_id, remote_id, name, can_write) VALUES (1, 'g', 'Google', 1)", []).map_err(|e| e.to_string())?;
        let book = conn.last_insert_rowid();
        conn.execute_batch("PRAGMA foreign_keys=ON;").map_err(|e| e.to_string())?;
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:people/c9\r\nFN:Anna Andersson\r\nEMAIL:anna@example.com\r\nTEL:+46 70 1\r\nEND:VCARD\r\n";
        conn.execute("INSERT INTO card_objects (book_id, href, url_path, raw) VALUES (?1, 'people/c9', 'people/c9', ?2)", rusqlite::params![book, raw]).map_err(|e| e.to_string())?;
        apply_card(conn, book, "people/c9", vcard::parse(raw).as_ref())?;
        Ok(contact_of_card(conn, book, "people/c9")?.unwrap())
    })
    .await
    .unwrap();
    let writes = fake.lock().unwrap().writes.len();

    let (a, g) = (anna.id.clone(), google.id.clone());
    let linked = db::pool::with_user_db(&f.pool, USER, move |conn| {
        let groups = crate::contacts::duplicates::view(conn)?.groups;
        let group = groups.iter().find(|x| x.members.iter().any(|m| m.id == a) && x.members.iter().any(|m| m.id == g)).expect("suggested");
        assert!(group.linkable);
        let input = crate::contacts::people::LinkInput { members: group.members.iter().map(|m| m.id.clone()).collect(), primary: a.clone(), token: group.token.clone() };
        crate::contacts::people::link(conn, &input, None, 1).map_err(|e| format!("{e:?}"))
    })
    .await
    .unwrap();
    assert_eq!(linked.primary.id, anna.id);

    // The server changes Anna's card; the next sync reads it, and she is still linked.
    {
        let mut s = fake.lock().unwrap();
        let data = s.cards["anna.vcf"].data.replace("FN:Anna Andersson", "FN:Anna B. Andersson");
        s.put("anna.vcf", &data);
    }
    f.sync().await;
    assert_eq!(fake.lock().unwrap().writes.len(), writes, "linking wrote nothing to the server");
    let (a, g) = (anna.id.clone(), google.id.clone());
    let people = db::pool::with_user_db(&f.pool, USER, crate::contacts::people::people).await.unwrap();
    assert_eq!(people.get(&a).map(|p| p.primary), Some(true));
    assert_eq!(people.get(&g).map(|p| p.id.as_str()), Some(linked.person.as_str()));
    assert_eq!(f.contact("anna@work.example").await.unwrap().name, "Anna B. Andersson");
}
