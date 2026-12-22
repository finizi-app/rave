//! ALLOW_CUSTOM_MAIL_SERVERS: a session signed in to its own mail server
//! works on that server only. The configured server (IMAP_HOST, SMTP_HOST)
//! never sees its password.

use super::*;
use crate::smtp::client::mock::MockSmtpClient;
use serde_json::json;

const LOGIN: &str = "carol@own.example";
const PASSWORD: &str = "own-server-password";

struct Env {
    app: Router,
    imap: Arc<MockImapClient>,
    smtp: Arc<MockSmtpClient>,
    headers: Vec<(&'static str, String)>,
    _t: TestEnv,
}

/// A router on the configured server imap.example.com / smtp.example.com,
/// with one session signed in to `imap` and `smtp`.
fn env(imap: ServerEndpoint, smtp: ServerEndpoint) -> Env {
    let mock = Arc::new(MockImapClient::new().with_folders(vec![ImapFolder {
        name: "INBOX".to_string(),
        delimiter: Some("/".to_string()),
        attributes: vec![],
    }]));
    let mut t = TestEnv::builder(LOGIN)
        .config(|c| {
            c.smtp_host = Some("smtp.example.com".to_string());
            c.allow_custom_mail_servers = true;
            // Fake hosts in this test; real DNS checks are covered elsewhere.
            c.fetch_allow_private_hosts = true;
        })
        .imap(mock.clone())
        .build();
    let smtp_mock = Arc::new(MockSmtpClient::new());
    t.services.smtp_client = smtp_mock.clone();
    // The session of this test: its own password and servers.
    let store = &t.services.store;
    let browser = store.create_browser();
    let (token, account) = store.add_account_to_browser(&browser, LOGIN.to_string(), PASSWORD.to_string(), t.hash.clone(), imap, smtp);
    let app = create_router(t.services.clone());
    Env { app, imap: mock, smtp: smtp_mock, headers: auth_headers(&browser, &account, &token), _t: t }
}

async fn call(e: &Env, method: &str, path: &str, body: Option<serde_json::Value>) -> StatusCode {
    let mut req = Request::builder().method(method).uri(path).header("x-requested-with", "XMLHttpRequest");
    for (name, value) in &e.headers {
        req = req.header(*name, value);
    }
    let req = match body {
        Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())).unwrap(),
        None => req.body(Body::empty()).unwrap(),
    };
    e.app.clone().oneshot(req).await.unwrap().status()
}

/// Folders, quota, a new folder and a send: everything the web app does
/// over IMAP and SMTP.
async fn use_the_mailbox(e: &Env) {
    assert_eq!(call(e, "GET", "/api/folders", None).await, StatusCode::OK);
    assert_eq!(call(e, "GET", "/api/quota", None).await, StatusCode::OK);
    let status = call(e, "POST", "/api/folders", Some(json!({ "name": "Receipts" }))).await;
    assert!(status.is_success(), "{status}");
    let send = json!({ "to": ["bob@example.com"], "subject": "Hi", "text_body": "Hello" });
    assert_eq!(call(e, "POST", "/api/messages/send", Some(send)).await, StatusCode::OK);
}

#[tokio::test]
async fn a_custom_server_session_works_on_its_own_server_only() {
    let e = env(
        ServerEndpoint { host: "imap.own.example".into(), port: 143, tls: false },
        ServerEndpoint { host: "smtp.own.example".into(), port: 465, tls: true },
    );
    use_the_mailbox(&e).await;

    let logins = e.imap.logins.lock().unwrap().clone();
    assert!(logins.len() >= 3, "folders, quota, create and the Sent copy: {logins:?}");
    for l in &logins {
        assert_eq!((l.host.as_str(), l.port, l.tls), ("imap.own.example", 143, false), "{l:?}");
        assert_eq!((l.email.as_str(), l.password.as_str()), (LOGIN, PASSWORD));
    }
    let used = e.smtp.used.lock().unwrap().clone();
    assert_eq!(used.len(), 1, "{used:?}");
    assert_eq!((used[0].0.as_str(), used[0].1), ("smtp.own.example", 465));
    // The configured server never sees the password.
    assert!(!logins.iter().any(|l| l.host == "imap.example.com"));
    assert!(!used.iter().any(|u| u.0 == "smtp.example.com"));
}

#[tokio::test]
async fn a_session_on_the_configured_server_uses_the_configured_server() {
    let e = env(
        ServerEndpoint { host: "imap.example.com".into(), port: 993, tls: true },
        ServerEndpoint { host: "smtp.example.com".into(), port: 587, tls: true },
    );
    use_the_mailbox(&e).await;

    let logins = e.imap.logins.lock().unwrap().clone();
    assert!(!logins.is_empty());
    assert!(logins.iter().all(|l| (l.host.as_str(), l.port, l.tls) == ("imap.example.com", 993, true)), "{logins:?}");
    let used = e.smtp.used.lock().unwrap().clone();
    assert_eq!(used.iter().map(|u| (u.0.as_str(), u.1)).collect::<Vec<_>>(), [("smtp.example.com", 587)]);
}
