//! Probes of sign-in and two-step verification from a security review: each
//! test is an attack (or a mistake) that worked before its fix. The server is
//! the real router with a fake IMAP server that accepts the password
//! (`second_factor::fake_imap`) and a software authenticator.

use super::second_factor::{Auth, Env, OTHER, PASSWORD, SoftKey, USER, account_failures, b64, code, fake_imap};
use super::*;
use crate::auth::session::AuthMethod;
use crate::auth::user_data::hash_email;
use std::sync::Mutex;

const ADMIN: &str = super::second_factor::ADMIN;

/// Enrol TOTP in the data directory `user_hash`; returns the secret.
fn enrol_totp(env: &Env, user_hash: &str) -> String {
    let secret = crate::mfa::totp::generate_secret().unwrap();
    let (enc, nonce) = env.services.mfa_crypto.encrypt(secret.as_bytes()).unwrap();
    crate::db::mfa::upsert_totp_secret(&test_open_db(&env.data, user_hash), &enc, &nonce).unwrap();
    secret
}

fn totp_now(secret: &str) -> String {
    totp_rs::TOTP::new(
        totp_rs::Algorithm::SHA1,
        6,
        1,
        30,
        totp_rs::Secret::Encoded(secret.to_string()).to_bytes().unwrap(),
        None,
        String::new(),
    )
    .unwrap()
    .generate_current()
    .unwrap()
}

/// A wrong code that is not the current one (nor one step either side).
fn wrong_code(secret: &str) -> String {
    let right = totp_now(secret);
    (0..1000).map(|n| format!("{:06}", n * 997 % 1_000_000)).find(|c| *c != right).unwrap()
}

fn auth_method(env: &Env, body: &serde_json::Value) -> Option<AuthMethod> {
    env.services.store.auth_method_of(body["account"]["id"].as_str()?)
}

// ---------------------------------------------------------------------------
// 1. Another spelling of the login
// ---------------------------------------------------------------------------

/// The data directory of an older sign-in as `Erik@example.com` (LOGIN_CASE
/// exact named it by the login as typed) has TOTP. The mail server ignores
/// case, so `erik@example.com` has the same password: it must get the same
/// directory, and with it the second step. Before: an empty directory, no
/// second step, and the mailbox.
#[tokio::test]
async fn another_spelling_of_the_login_still_needs_the_second_factor() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    std::fs::remove_dir_all(std::path::Path::new(&env.data).join(hash_email(USER))).unwrap();
    let typed = hash_email("Erik@example.com");
    provision_user_db(&env.data, &typed);
    crate::users::record_login(&env.services.server_db, "Erik@example.com", &typed).await;
    let secret = enrol_totp(&env, &typed);

    for spelling in ["erik@example.com", "ERIK@EXAMPLE.COM", "Erik@example.com"] {
        let (status, body) = env.login(spelling, PASSWORD, serde_json::json!({})).await;
        assert_eq!((status, body["mfa_required"].as_bool()), (StatusCode::OK, Some(true)), "{spelling}: {body}");
    }
    let (status, body) = env.login("erik@example.com", PASSWORD, serde_json::json!({ "totp_code": totp_now(&secret) })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(!std::path::Path::new(&env.data).join(hash_email("erik@example.com")).exists(), "no second directory");
}

/// The same for a directory the server database never recorded (made before
/// it existed): found at start from the address in its identity.
#[tokio::test]
async fn an_unrecorded_older_directory_is_found_from_its_identity() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    std::fs::remove_dir_all(std::path::Path::new(&env.data).join(hash_email(USER))).unwrap();
    let typed = hash_email("Erik@example.com");
    provision_user_db(&env.data, &typed);
    let conn = test_open_db(&env.data, &typed);
    crate::db::identities::create_identity(
        &conn,
        &crate::db::identities::CreateIdentity {
            email: "Erik@example.com".into(),
            display_name: String::new(),
            signature_html: String::new(),
            is_default: true,
        },
    )
    .unwrap();
    enrol_totp(&env, &typed);
    crate::users::login_case::backfill_logins(&env.data, &env.services.server_db).await.unwrap();
    let (status, body) = env.login("erik@EXAMPLE.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!((status, body["mfa_required"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
}

/// Two directories could be the login's, and the one of the spelling typed
/// lacks the second factor the other has: refused, for an administrator to
/// look at, rather than guessed.
#[tokio::test]
async fn a_spelling_whose_directory_lacks_the_factor_of_another_is_refused() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    let (upper, lower) = (hash_email("Erik@example.com"), hash_email("erik@example.com"));
    provision_user_db(&env.data, &upper);
    provision_user_db(&env.data, &lower);
    crate::users::record_login(&env.services.server_db, "Erik@example.com", &upper).await;
    enrol_totp(&env, &upper);
    let (status, body) = env.login("erik@example.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "ACCOUNT_NEEDS_ADMIN"), "{body}");
    let (status, body) = env.login("Erik@example.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!(body["mfa_required"], true, "{status} {body}");
}

/// With a user directory only its logins sign in, in its spelling: not an
/// alias the mail server also accepts (`erik` for `erik@example.com` with
/// Dovecot's default realm), and an administrator's other spelling finds
/// the administrator's two-step verification.
#[tokio::test]
async fn with_a_user_directory_only_listed_logins_sign_in() {
    let env = Env::new().await;
    let (status, body) = env.login("erik", PASSWORD, serde_json::json!({})).await;
    assert_eq!((status, code(&body)), (StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS"), "not listed: {body}");
    let (status, body) = env.login("someone@example.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    let (status, body) = env.login("Erik@Example.COM", PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["account"]["email"], "erik@example.com");

    enrol_totp(&env, &hash_email(ADMIN));
    let (status, body) = env.login("ADMIN@example.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!((status, body["mfa_required"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
}

// ---------------------------------------------------------------------------
// 2. Custom mail servers
// ---------------------------------------------------------------------------

/// With ALLOW_CUSTOM_MAIL_SERVERS an attacker signs in as the victim against
/// their own IMAP server, which takes any password. Before: the victim's
/// data directory (two-step verification skipped, contacts, settings...).
/// Now: a directory of their own, bound to that server, and no
/// administration even for an address in RAVE_ADMINS.
#[tokio::test]
async fn a_custom_mail_server_never_opens_the_configured_servers_data() {
    let attacker_port = fake_imap(Arc::new(Mutex::new(vec!["anything".to_string()]))).await;
    let env = Env::with(move |c| {
        c.user_directory_command = None;
        c.allow_custom_mail_servers = true;
        c.custom_servers_allow_plain_imap = true;
        c.fetch_allow_private_hosts = true;
        c.fetch_allowed_ports = attacker_port.to_string();
    })
    .await;
    let victim = hash_email(USER);
    enrol_totp(&env, &victim);
    let body = serde_json::json!({
        "email": USER, "password": "anything",
        "imap_host": "127.0.0.1", "imap_port": attacker_port, "imap_tls": false,
        "smtp_host": "127.0.0.1", "smtp_port": 587, "smtp_tls": true,
    });
    let (status, answer) = env.send("POST", "/api/auth/login", None, Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let scoped = crate::users::login_case::custom_host_hash(
        USER,
        &crate::users::login_case::CustomServer::new("127.0.0.1", attacker_port, false),
    );
    let sessions = env.services.store.user_sessions(&victim);
    assert!(sessions.is_empty(), "no session in the victim's directory");
    assert_eq!(env.services.store.user_sessions(&scoped).len(), 1);
    assert_eq!(answer["account"]["isAdmin"], false);

    // The same address in another case or with the configured host's
    // name in another case is still the other server's or the victim's.
    let (status, again) = env.send("POST", "/api/auth/login", None, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    assert_eq!(env.services.store.user_sessions(&scoped).len(), 2, "the same bound directory");
}

/// A session on another mail server is never an administrator's, whatever
/// its address; with a user directory such a sign-in is refused outright.
#[tokio::test]
async fn administration_and_user_directories_are_for_the_configured_server_only() {
    let env = Env::with(|c| c.allow_custom_mail_servers = true).await;
    let store = &env.services.store;
    let browser = store.create_browser();
    let endpoint = |host: &str| ServerEndpoint { host: host.to_string(), port: 993, tls: true };
    let (token, account) = store.add_account_to_browser(
        &browser,
        ADMIN.to_string(),
        PASSWORD.to_string(),
        crate::users::login_case::custom_host_hash(ADMIN, &crate::users::login_case::CustomServer::new("imap.other.example", 993, true)),
        endpoint("imap.other.example"),
        endpoint("smtp.other.example"),
    );
    store.set_auth_method(&account, AuthMethod::PasswordTotp);
    env.services.admin.stamp_ago(&account, Duration::from_secs(1));
    let auth: Auth = (browser, account, token);
    let (status, body) = env.send("GET", "/api/admin/users", Some(&auth), None).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, "NOT_ADMIN"), "{body}");
    let (_, body) = env.send("GET", "/api/auth/session", Some(&auth), None).await;
    assert_eq!(body["user"]["isAdmin"], false);

    let attacker_port = fake_imap(Arc::new(Mutex::new(vec!["anything".to_string()]))).await;
    let login = serde_json::json!({
        "email": USER, "password": "anything", "imap_host": "127.0.0.1", "imap_port": attacker_port, "imap_tls": false,
    });
    let (status, body) = env.send("POST", "/api/auth/login", None, Some(login)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

// ---------------------------------------------------------------------------
// 3. What counts as two-step verification
// ---------------------------------------------------------------------------

/// Register a passwordless (PRF) passkey for the session's user.
async fn enrol_passwordless(env: &Env, auth: &Auth, key: &SoftKey) {
    let (status, begin) =
        env.send("POST", "/api/mfa/passkey/register/begin", Some(auth), Some(serde_json::json!({ "name": "Laptop" }))).await;
    assert_eq!(status, StatusCode::OK, "{begin}");
    let mut credential = key.create(&begin["options"]);
    credential["clientExtensionResults"] = serde_json::json!({ "prf": { "results": { "first": b64(&[7u8; 32]) } } });
    let (status, body) = env
        .send(
            "POST",
            "/api/mfa/passkey/register/complete",
            Some(auth),
            Some(serde_json::json!({ "nonce": begin["nonce"], "credential": credential })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// An administrator with only a passwordless passkey (beside a working
/// password) has no second step: the admin routes refuse, and a
/// re-authentication demands the passkey rather than taking the password
/// alone. Before: counted as two-step, and `reauth` asked for nothing more.
#[tokio::test]
async fn a_passwordless_passkey_is_asked_for_and_counts_only_with_passkey_only() {
    let env = Env::new().await;
    let admin = env.session(ADMIN);
    let mut key = SoftKey::new();
    enrol_passwordless(&env, &admin, &key).await;

    let (status, body) = env.send("GET", "/api/admin/users", Some(&admin), None).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, "ADMIN_2FA_REQUIRED"));

    // Settings → Security's re-authentication wants the passkey too.
    let (status, body) =
        env.send("POST", "/api/mfa/reauth", Some(&admin), Some(serde_json::json!({ "password": PASSWORD }))).await;
    assert_eq!((status, code(&body)), (StatusCode::BAD_REQUEST, "PASSKEY_REQUIRED"), "{body}");
    let (status, challenge) = env.send("POST", "/api/mfa/second-factor/challenge", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{challenge}");
    assert!(challenge["options"]["publicKey"]["extensions"].get("prf").is_none(), "no PRF for re-authentication");
    let reauth = serde_json::json!({
        "password": PASSWORD,
        "passkey_assertion": { "nonce": challenge["nonce"], "credential": key.get(&challenge["options"]) }
    });
    let (status, body) = env.send("POST", "/api/mfa/reauth", Some(&admin), Some(reauth)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // With passkey-only sign-in it is the second step, for a session that used it.
    let (status, body) = env
        .send("PUT", "/api/mfa/settings/passkey-only", Some(&admin), Some(serde_json::json!({ "enabled": true })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = env.send("GET", "/api/admin/users", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "stepped up by the passkey re-authentication: {body}");
    let other = env.session(ADMIN);
    let (status, body) = env.send("GET", "/api/admin/users", Some(&other), None).await;
    assert_eq!((status, code(&body)), (StatusCode::UNAUTHORIZED, "REAUTH_REQUIRED"), "a password-only session");
}

/// Passwordless sign-in challenges: one source asking for many unknown or
/// unenrolled addresses stores nothing (their fake challenges are not kept),
/// so it cannot fill the pool; the owner still gets a real one. Before: each
/// fake was stored, and a full pool refused everyone.
#[tokio::test]
async fn fake_passwordless_challenges_cannot_fill_the_pool() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    let erik = env.session(USER);
    enrol_passwordless(&env, &erik, &SoftKey::new()).await;
    let pk = &env.services.passkey_service;
    pk.pending_auth.clear();
    let mut asked = 0;
    for n in 0..40 {
        let login = if n % 2 == 0 { format!("nobody{n}@example.com") } else { OTHER.to_string() };
        let (status, body) = env
            .send_from("198.51.100.7", "POST", "/api/auth/mfa/passkey/login/begin", None, Some(serde_json::json!({ "email": login })))
            .await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["nonce"].is_string() && body["options"]["publicKey"]["allowCredentials"].is_array());
        asked += 1;
    }
    assert!(asked >= 2, "the rate limit let some through ({asked})");
    assert_eq!(pk.pending_auth.len(), 0, "fake challenges are not stored");
    let (status, body) = env
        .send_from("192.0.2.10", "POST", "/api/auth/mfa/passkey/login/begin", None, Some(serde_json::json!({ "email": USER })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(pk.pending_auth.contains_key(body["nonce"].as_str().unwrap()), "the owner's challenge is real");
}

/// The session records how it was signed in.
#[tokio::test]
async fn the_session_records_how_it_was_signed_in() {
    let env = Env::new().await;
    let (_, body) = env.login(OTHER, PASSWORD, serde_json::json!({})).await;
    assert_eq!(auth_method(&env, &body), Some(AuthMethod::Password));
    let secret = enrol_totp(&env, &hash_email(OTHER));
    let (_, body) = env.login(OTHER, PASSWORD, serde_json::json!({ "totp_code": totp_now(&secret) })).await;
    assert_eq!(auth_method(&env, &body), Some(AuthMethod::PasswordTotp), "{body}");
    let mut key = SoftKey::new();
    env.enrol(&env.session(USER), &key, "Phone").await;
    let (_, body) = env.sign_in_with(USER, PASSWORD, &mut key).await;
    assert_eq!(auth_method(&env, &body), Some(AuthMethod::PasswordPasskey), "{body}");
}

// ---------------------------------------------------------------------------
// 4. Lockout
// ---------------------------------------------------------------------------

/// Anyone may send Erik's address with a wrong password and any code. Before:
/// five of those locked Erik out for 15 minutes, everywhere. Now only the
/// source that sends them is locked out.
#[tokio::test]
async fn a_stranger_cannot_lock_the_owner_out() {
    let env = Env::new().await;
    let secret = enrol_totp(&env, &hash_email(USER));
    let conn = env.db(USER);
    for _ in 0..8 {
        let (status, _) = env.login_from("198.51.100.7", USER, "guess", serde_json::json!({ "totp_code": "123456" })).await;
        assert!(status == StatusCode::UNAUTHORIZED || status == StatusCode::TOO_MANY_REQUESTS, "{status}");
    }
    assert!(crate::mfa::totp::is_locked_out_from(&conn, "198.51.100.7").unwrap(), "the stranger is");
    assert_eq!(account_failures(&conn), 0, "the account is not");
    let (status, body) =
        env.login_from("192.0.2.10", USER, PASSWORD, serde_json::json!({ "totp_code": totp_now(&secret) })).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// Wrong codes after the right password still lock the account (whoever
/// knows the password), from any address; the lock runs out, and its count
/// with it.
#[tokio::test]
async fn wrong_codes_after_the_right_password_lock_the_account() {
    let env = Env::new().await;
    let secret = enrol_totp(&env, &hash_email(USER));
    let conn = env.db(USER);
    for n in 0..5 {
        let ip = format!("203.0.113.{n}");
        let (status, _) = env.login_from(&ip, USER, PASSWORD, serde_json::json!({ "totp_code": wrong_code(&secret) })).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(crate::mfa::totp::is_locked_out(&conn).unwrap());
    let (status, _) = env.login_from("192.0.2.10", USER, PASSWORD, serde_json::json!({ "totp_code": totp_now(&secret) })).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "locked");
    conn.execute("UPDATE mfa_lockout SET locked_until = unixepoch() - 1", []).unwrap();
    let (status, _) = env.login_from("192.0.2.11", USER, PASSWORD, serde_json::json!({ "totp_code": wrong_code(&secret) })).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(account_failures(&conn), 1, "the count started over when the lock ran out");
}

/// Answers to no challenge of the account's (made up, used, another
/// account's) and an unreachable mail server are not failures to count.
#[tokio::test]
async fn unknown_challenges_and_an_unreachable_server_are_not_counted() {
    let mut env = Env::new().await;
    let key = SoftKey::new();
    env.enrol(&env.session(USER), &key, "Phone").await;
    let conn = env.db(USER);
    for n in 0..6 {
        let assertion = serde_json::json!({ "passkey_assertion": { "nonce": format!("made-up-{n}"), "credential": {} } });
        let (status, _) = env.login_from(&format!("192.0.2.{}", 40 + n), USER, PASSWORD, assertion).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let counted: i64 = conn.query_row("SELECT COALESCE(SUM(failed_count), 0) FROM mfa_lockout_sources", [], |r| r.get(0)).unwrap();
    assert_eq!(counted, 0);
    // The mail server is down (nothing listens on its port).
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut config = (*env.services.config).clone();
    config.imap_port = closed;
    config.imap_connect_host = Some("127.0.0.1".to_string());
    config.tls_enabled = false;
    env.services.config = Arc::new(config.clone());
    env.services.transport = Arc::new(crate::mail_transport::MailTransport::from_config(&config));
    env.fresh();
    let first_body = serde_json::json!({
        "email": USER, "password": PASSWORD, "imap_host": "imap.example.com", "imap_port": closed, "imap_tls": false,
    });
    let (_, first) = env.send_from("192.0.2.21", "POST", "/api/auth/login", None, Some(first_body)).await;
    let mut key = key;
    let answer = key.get(&first["passkey"]["options"]);
    let body = serde_json::json!({
        "email": USER, "password": PASSWORD, "imap_host": "imap.example.com", "imap_port": closed, "imap_tls": false,
        "passkey_assertion": { "nonce": first["passkey"]["nonce"], "credential": answer },
    });
    let (status, _) = env.send_from("192.0.2.21", "POST", "/api/auth/login", None, Some(body)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let sources: i64 = conn.query_row("SELECT COALESCE(SUM(failed_count), 0) FROM mfa_lockout_sources", [], |r| r.get(0)).unwrap();
    assert_eq!((sources, account_failures(&conn)), (0, 0));
}

// ---------------------------------------------------------------------------
// 5. Challenges cannot be used up by others
// ---------------------------------------------------------------------------

/// Sign-in challenges are handed out before the password, to anyone. Before
/// e3985c0: one shared pool of 10 000 for every account and purpose. Then:
/// five per account and purpose, the oldest replaced, so five requests from
/// anyone else threw out the challenge Erik was answering. Now: five per
/// account, purpose and source; others' requests never replace his.
#[tokio::test]
async fn the_owners_challenge_survives_requests_from_other_sources() {
    let env = Env::new().await;
    let mut key = SoftKey::new();
    let erik = env.session(USER);
    env.enrol(&erik, &key, "Phone").await;
    let (status, first) = env.login_from("192.0.2.10", USER, PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    for n in 0..5 {
        let (status, body) = env.login_from(&format!("198.51.100.{n}"), USER, "x", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    for _ in 0..4 {
        env.login_from("203.0.113.9", USER, "x", serde_json::json!({})).await;
    }
    let answer = key.get(&first["passkey"]["options"]);
    let assertion = serde_json::json!({ "passkey_assertion": { "nonce": first["passkey"]["nonce"], "credential": answer } });
    let (status, body) = env.login_from("192.0.2.10", USER, PASSWORD, assertion).await;
    assert_eq!(status, StatusCode::CREATED, "Erik's challenge was still there: {body}");

    // One source asking often replaces only its own oldest.
    use crate::mfa::second_factor::{MAX_PER_SOURCE, Purpose};
    let pk = &env.services.passkey_service;
    let user = hash_email(USER);
    for _ in 0..3 {
        env.login_from("203.0.113.9", USER, "x", serde_json::json!({})).await;
    }
    assert_eq!(pk.pending_second_factor(&user, Purpose::SignIn), 5 + MAX_PER_SOURCE);
    // Re-authentication has a budget of its own, and another account is not touched.
    let (status, challenge) = env.send("POST", "/api/mfa/second-factor/challenge", Some(&erik), None).await;
    assert_eq!(status, StatusCode::OK, "{challenge}");
    assert_eq!(pk.pending_second_factor(&user, Purpose::Reauth), 1);
    assert_eq!(pk.pending_second_factor(&hash_email(OTHER), Purpose::SignIn), 0);
}

/// Starting ceremonies is rate-limited per address, and an IPv6 address
/// counts by its /64 (sign-in too).
#[tokio::test]
async fn ceremonies_are_rate_limited_and_ipv6_counts_by_its_prefix() {
    let env = Env::new().await;
    let erik = env.session(USER);
    env.enrol(&erik, &SoftKey::new(), "Phone").await;
    let mut statuses = Vec::new();
    for _ in 0..30 {
        statuses.push(env.send_from("192.0.2.30", "POST", "/api/mfa/second-factor/challenge", Some(&erik), None).await.0);
    }
    assert!(statuses.contains(&StatusCode::TOO_MANY_REQUESTS), "{statuses:?}");

    let mut statuses = Vec::new();
    for n in 1..=6 {
        statuses.push(env.login_from(&format!("2001:db8:5:6::{n:x}"), OTHER, "x", serde_json::json!({})).await.0);
    }
    assert_eq!(statuses[5], StatusCode::TOO_MANY_REQUESTS, "{statuses:?}");
    let (status, _) = env.login_from("2001:db8:5:7::1", OTHER, "x", serde_json::json!({})).await;
    assert_ne!(status, StatusCode::TOO_MANY_REQUESTS, "another /64");
}

// ---------------------------------------------------------------------------
// 6. Changing factors needs a fresh re-authentication
// ---------------------------------------------------------------------------

/// A taken-over session (no password) cannot add, remove or replace a
/// second factor, nor switch passkey-only. Before: all of it with the
/// session cookie alone.
#[tokio::test]
async fn changing_factors_needs_a_fresh_reauthentication() {
    let env = Env::new().await;
    let erik = env.plain_session(USER);
    let key = SoftKey::new();
    let attempts = [
        ("POST", "/api/mfa/totp/setup", serde_json::json!({})),
        ("POST", "/api/mfa/totp/confirm", serde_json::json!({ "secret": "JBSWY3DPEHPK3PXP", "code": "123456" })),
        ("DELETE", "/api/mfa/totp", serde_json::json!({})),
        ("POST", "/api/mfa/second-factor/register/begin", serde_json::json!({ "name": "Mine" })),
        ("POST", "/api/mfa/second-factor/register/complete", serde_json::json!({ "nonce": "x", "credential": {} })),
        ("DELETE", "/api/mfa/second-factor/keys/abc", serde_json::json!({})),
        ("POST", "/api/mfa/passkey/register/begin", serde_json::json!({ "name": "Mine" })),
        ("POST", "/api/mfa/passkey/register/complete", serde_json::json!({ "nonce": "x", "credential": {} })),
        ("DELETE", "/api/mfa/passkeys/abc", serde_json::json!({})),
        ("PUT", "/api/mfa/settings/passkey-only", serde_json::json!({ "enabled": false })),
    ];
    for (method, uri, body) in &attempts {
        let (status, answer) = env.send(method, uri, Some(&erik), Some(body.clone())).await;
        assert_eq!((status, code(&answer)), (StatusCode::UNAUTHORIZED, "REAUTH_REQUIRED"), "{method} {uri}");
    }

    // No factor yet: the password alone confirms.
    let (status, body) = env.send("POST", "/api/mfa/reauth", Some(&erik), Some(serde_json::json!({ "password": "wrong" }))).await;
    assert_eq!((status, code(&body)), (StatusCode::FORBIDDEN, "INVALID_CURRENT_PASSWORD"));
    let (status, body) = env.send("POST", "/api/mfa/reauth", Some(&erik), Some(serde_json::json!({ "password": PASSWORD }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = env.enrol(&erik, &key, "Phone").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // With a factor, a new session must show it too.
    let later = env.plain_session(USER);
    let (status, body) = env.send("POST", "/api/mfa/reauth", Some(&later), Some(serde_json::json!({ "password": PASSWORD }))).await;
    assert_eq!((status, code(&body)), (StatusCode::BAD_REQUEST, "PASSKEY_REQUIRED"), "{body}");
    let id = b64(&key.cred_id);
    let (status, _) = env.send("DELETE", &format!("/api/mfa/second-factor/keys/{id}"), Some(&later), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A stale re-authentication is no longer enough.
    env.services.admin.stamp_ago(&later.1, crate::routes::admin::REAUTH_TTL + Duration::from_secs(1));
    let (status, _) = env.send("DELETE", &format!("/api/mfa/second-factor/keys/{id}"), Some(&later), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// TOTP is never replaced over an enrolled one: remove it first.
#[tokio::test]
async fn totp_confirm_refuses_to_replace_an_enrolled_authenticator() {
    let env = Env::new().await;
    let erik = env.session(USER);
    let old = enrol_totp(&env, &hash_email(USER));
    let new_secret = crate::mfa::totp::generate_secret().unwrap();
    let (status, body) = env
        .send(
            "POST",
            "/api/mfa/totp/confirm",
            Some(&erik),
            Some(serde_json::json!({ "secret": new_secret, "code": totp_now(&new_secret) })),
        )
        .await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "TOTP_ALREADY_ENROLLED"), "{body}");
    let (status, body) = env
        .login(USER, PASSWORD, serde_json::json!({ "totp_code": totp_now(&old) }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "the old one still works: {body}");
}

// ---------------------------------------------------------------------------
// 7. Fail closed
// ---------------------------------------------------------------------------

/// The user's database cannot be read. Before: read as "no two-step
/// verification", and the password alone signed in.
#[tokio::test]
async fn an_unreadable_database_refuses_sign_in() {
    let env = Env::new().await;
    enrol_totp(&env, &hash_email(USER));
    let db = std::path::Path::new(&env.data).join(hash_email(USER)).join("db.sqlite");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
    std::fs::write(&db, b"this is not a database, and it is long enough to be read as a header..").unwrap();
    let (status, body) = env.login(USER, PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

// ---------------------------------------------------------------------------
// 8. What the answer before the password tells
// ---------------------------------------------------------------------------

/// An unknown login, and one without two-step verification, get the answer
/// a wrong password gets: no challenge, no credential ids.
#[tokio::test]
async fn unknown_and_unenrolled_logins_get_no_challenge() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    for login in ["nobody@example.com", OTHER] {
        let (status, body) = env.login(login, "wrong", serde_json::json!({})).await;
        assert_eq!((status, code(&body)), (StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS"), "{login}: {body}");
        assert!(body.get("passkey").is_none() && body.get("mfa_required").is_none());
    }
    assert!(!std::path::Path::new(&env.data).join(hash_email("nobody@example.com")).exists(), "nothing made");
}

// ---------------------------------------------------------------------------
// 9. An administrator's reset of two-step verification
// ---------------------------------------------------------------------------

/// The reset signs the user out everywhere and revokes their app tokens
/// (whoever made it necessary may hold one), unless asked to keep them.
#[tokio::test]
async fn resetting_two_step_signs_the_user_out_unless_kept() {
    let env = Env::new().await;
    let admin = env.session(ADMIN);
    env.enrol(&admin, &SoftKey::new(), "Admin key").await;
    env.services.store.set_auth_method(&admin.1, AuthMethod::PasswordPasskey);
    let user = hash_email(USER);
    let token = |id: &'static str| {
        let user = user.clone();
        move |c: &rusqlite::Connection| {
            crate::db::app_tokens::create(
                c,
                &crate::db::app_tokens::NewToken {
                    id,
                    user_hash: &user,
                    login: USER,
                    name: "Badge",
                    scope: "unread:read",
                    secret_sha256: "00",
                    created_at: 1,
                },
                10,
            )
        }
    };
    for keep in [true, false] {
        enrol_totp(&env, &user);
        let erik = env.session(USER);
        crate::db::server::with_server_db(&env.services.server_db, token(if keep { "t1" } else { "t2" })).await.unwrap();
        let body = if keep { Some(serde_json::json!({ "keepSessions": true })) } else { None };
        let (status, answer) = env.send("POST", &format!("/api/admin/users/{USER}/reset-two-step"), Some(&admin), body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["signedOut"], !keep);
        let (status, _) = env.send("GET", "/api/auth/session", Some(&erik), None).await;
        assert_eq!(status == StatusCode::OK, keep, "keep={keep}");
        let tokens = crate::db::server::with_server_db(&env.services.server_db, {
            let user = user.clone();
            move |c| crate::db::app_tokens::list(c, &user)
        })
        .await
        .unwrap();
        assert_eq!(tokens.is_empty(), !keep, "keep={keep}: {tokens:?}");
    }
    let log = crate::db::server::with_server_db(&env.services.server_db, |c| crate::db::server::list_admin_log(c, 10))
        .await
        .unwrap();
    assert!(log.iter().any(|e| e.detail.as_deref().is_some_and(|d| d.contains("signed_out=true"))), "{log:?}");
}

// ===========================================================================
// Follow-up review of e3985c0: each probe below worked before its fix.
// ===========================================================================

/// A store that saves sessions in `dir` (SESSION_PERSIST), as after a restart
/// when made again on the same directory.
fn persisting(dir: &std::path::Path) -> Arc<crate::auth::session::SessionStore> {
    Arc::new(
        crate::auth::session::SessionStore::new(Duration::from_secs(3600))
            .with_persistence(crate::auth::session_persist::SessionPersist::new(dir).unwrap()),
    )
}

/// A session saved in `user_hash` for `login` on `host`:`port` (TLS or not),
/// then the server "restarted": a new store on the same files.
fn saved_session(env: &mut Env, dir: &std::path::Path, login: &str, user_hash: &str, host: &str, port: u16, tls: bool) -> Auth {
    let store = persisting(dir);
    let browser = store.create_browser();
    let (token, account) = store.add_account_to_browser(
        &browser,
        login.to_string(),
        PASSWORD.to_string(),
        user_hash.to_string(),
        ServerEndpoint { host: host.to_string(), port, tls },
        ServerEndpoint { host: "smtp.example.com".to_string(), port: 587, tls: false },
    );
    env.services.store = persisting(dir);
    env.fresh();
    (browser, account, token)
}

// --- 1. The client chose its own source address --------------------------------

/// Behind a trusted proxy that neither sets nor strips X-Real-IP (Caddy's
/// default), the client sent a new X-Real-IP with every guess. Before: each
/// was a new source, so the per-source lock never came. Now X-Real-IP is
/// read only with CLIENT_IP_HEADER, and X-Forwarded-For from the right: the
/// address the proxy appended.
#[tokio::test]
async fn a_client_cannot_choose_its_source_address() {
    let env = Env::with(|c| c.trusted_proxies = "127.0.0.1/32".to_string()).await;
    enrol_totp(&env, &hash_email(USER));
    for n in 0..8 {
        let spoofed = format!("203.0.113.{n}");
        let xff = format!("{spoofed}, 198.51.100.7");
        let headers = [("x-real-ip", spoofed.as_str()), ("x-forwarded-for", xff.as_str())];
        let body = serde_json::json!({
            "email": USER, "password": "guess", "totp_code": "123456",
            "imap_host": "imap.example.com", "imap_port": env.imap_port, "imap_tls": false,
        });
        env.send_with("127.0.0.1", &headers, "POST", "/api/auth/login", None, Some(body)).await;
    }
    let conn = env.db(USER);
    assert!(crate::mfa::totp::is_locked_out_from(&conn, "198.51.100.7").unwrap(), "the address the proxy saw is locked");
    for n in 0..8 {
        assert!(!crate::mfa::totp::is_locked_out_from(&conn, &format!("203.0.113.{n}")).unwrap());
    }
}

// --- 2. TOTP guessed in parallel -----------------------------------------------

/// Someone with the password sends 60 wrong codes at once, from 60 sources.
/// Before: every request passed the lock check before any failure was
/// counted, and all 60 codes were compared. Now the lock is read again with
/// the comparison, in one write transaction: at most five are compared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_wrong_codes_are_compared_at_most_five_times() {
    let env = Env::new().await;
    let secret = enrol_totp(&env, &hash_email(USER));
    let wrong = wrong_code(&secret);
    let guesses = (0..60).map(|n| {
        let (env, wrong) = (&env, wrong.clone());
        async move {
            let ip = format!("10.{}.{}.1", n / 200, n % 200);
            env.login_from(&ip, USER, PASSWORD, serde_json::json!({ "totp_code": wrong })).await.0
        }
    });
    let statuses = futures::future::join_all(guesses).await;
    assert!(statuses.iter().all(|s| *s == StatusCode::UNAUTHORIZED), "{statuses:?}");
    let conn = env.db(USER);
    let compared = account_failures(&conn);
    assert!(compared <= crate::mfa::totp::MAX_FAILURES, "{compared} codes were compared");
    assert!(crate::mfa::totp::is_locked_out(&conn).unwrap());
    let (status, _) = env.login_from("192.0.2.200", USER, PASSWORD, serde_json::json!({ "totp_code": totp_now(&secret) })).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "locked, also for the right code");
}

// --- 4. The configured server decided by its host alone --------------------------

/// With ALLOW_CUSTOM_MAIL_SERVERS someone runs an IMAP server that takes any
/// password on another port of the configured host (or sends `imap_tls`
/// other than configured). Before: the host alone made it the configured
/// server: Erik's data directory, and administration for an administrator's
/// address. Now host, port and TLS must all match.
#[tokio::test]
async fn another_port_of_the_configured_host_is_another_server() {
    let port = fake_imap(Arc::new(Mutex::new(vec!["anything".to_string()]))).await;
    let env = Env::with(move |c| {
        c.user_directory_command = None;
        c.allow_custom_mail_servers = true;
        c.custom_servers_allow_plain_imap = true;
        c.fetch_allow_private_hosts = true;
        c.fetch_allowed_ports = port.to_string();
        // The configured host is localhost; the sign-in spells it LOCALHOST
        // on another port, which is a different server.
        c.imap_host = Some("localhost".to_string());
    })
    .await;
    let body = |login: &str| {
        serde_json::json!({
            "email": login, "password": "anything", "imap_host": "LOCALHOST", "imap_port": port, "imap_tls": false,
            "smtp_tls": true,
        })
    };
    let (status, answer) = env.send("POST", "/api/auth/login", None, Some(body(USER))).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert!(env.services.store.user_sessions(&hash_email(USER)).is_empty(), "not Erik's directory");
    let own = crate::users::login_case::custom_host_hash(USER, &crate::users::login_case::CustomServer::new("LOCALHOST", port, false));
    assert_eq!(env.services.store.user_sessions(&own).len(), 1);
    let (_, answer) = env.send("POST", "/api/auth/login", None, Some(body(ADMIN))).await;
    assert_eq!(answer["account"]["isAdmin"], false, "{answer}");
}

/// A custom server on a private address is refused unless the operator
/// allows private hosts (and the port is allowed), on the login probe and on
/// later IMAP/SMTP connections.
#[tokio::test]
async fn custom_server_private_address_is_refused_unless_allowed() {
    let port = fake_imap(Arc::new(Mutex::new(vec!["anything".to_string()]))).await;
    let env = Env::with(move |c| {
        c.user_directory_command = None;
        c.allow_custom_mail_servers = true;
        c.custom_servers_allow_plain_imap = true;
        c.fetch_allowed_ports = port.to_string();
    })
    .await;
    let body = serde_json::json!({
        "email": USER, "password": "anything", "imap_host": "127.0.0.1", "imap_port": port, "imap_tls": false,
        "smtp_tls": true,
    });
    let (status, answer) = env.send("POST", "/api/auth/login", None, Some(body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert!(env.services.store.user_sessions(&hash_email(USER)).is_empty());
    let custom = crate::users::login_case::custom_host_hash(USER, &crate::users::login_case::CustomServer::new("127.0.0.1", port, false));
    assert!(env.services.store.user_sessions(&custom).is_empty());
}

/// A custom mail server over plain IMAP would get the password in the clear:
/// refused unless CUSTOM_SERVERS_ALLOW_PLAIN_IMAP. Before: allowed.
#[tokio::test]
async fn plain_imap_to_a_custom_server_is_refused_unless_allowed() {
    let env = Env::with(|c| {
        c.user_directory_command = None;
        c.allow_custom_mail_servers = true;
    })
    .await;
    let port = fake_imap(Arc::new(Mutex::new(vec!["anything".to_string()]))).await;
    let body = serde_json::json!({
        "email": USER, "password": "anything", "imap_host": "127.0.0.1", "imap_port": port, "imap_tls": false,
    });
    let (status, answer) = env.send("POST", "/api/auth/login", None, Some(body)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    // The configured server over plain IMAP (as configured) is fine.
    let (status, answer) = env.login(OTHER, PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
}

// --- 5. Aliases and Unicode case without a user directory ------------------------

/// LOGIN_REQUIRE_ADDRESS: the mail server also takes `erik` for
/// erik@example.com (a default realm). Before: a second person to Rave, with
/// a directory of its own and without Erik's two-step verification. Now
/// refused before the mail server is asked.
#[tokio::test]
async fn login_require_address_refuses_a_bare_name() {
    let env = Env::with(|c| {
        c.user_directory_command = None;
        c.login_require_address = true;
    })
    .await;
    enrol_totp(&env, &hash_email(USER));
    for login in ["erik", "erik@", "@example.com", "erik @example.com"] {
        let (status, body) = env.login(login, PASSWORD, serde_json::json!({})).await;
        assert_eq!((status, code(&body)), (StatusCode::BAD_REQUEST, "LOGIN_NOT_ADDRESS"), "{login}: {body}");
    }
    assert!(!std::path::Path::new(&env.data).join(hash_email("erik")).exists());
    let (status, body) = env.login(&format!("  {USER} "), PASSWORD, serde_json::json!({})).await;
    assert_eq!((status, body["mfa_required"].as_bool()), (StatusCode::OK, Some(true)), "trimmed: {body}");
}

/// The server database compared logins with SQLite's `lower()`, which only
/// knows ASCII: `ÖRJAN@` and `örjan@` were two logins, so the second got a
/// new directory without the first one's two-step verification.
#[tokio::test]
async fn logins_are_compared_in_unicode_lower_case() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    let upper = hash_email("ÖRJAN@example.com");
    provision_user_db(&env.data, &upper);
    crate::users::record_login(&env.services.server_db, "ÖRJAN@example.com", &upper).await;
    enrol_totp(&env, &upper);
    let (status, body) = env.login("örjan@example.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!((status, body["mfa_required"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
}

// --- 6a / 9. Sessions restored after a restart -------------------------------------

/// A session saved before this fix by a sign-in on another port of the
/// configured host, in Erik's directory. Before: restored as it was (the
/// host matched). Now refused: sign-in gives that server another directory.
#[tokio::test]
async fn a_saved_session_in_a_directory_sign_in_would_not_give_is_dropped() {
    let mut env = Env::with(|c| {
        c.user_directory_command = None;
        c.allow_custom_mail_servers = true;
        c.custom_servers_allow_plain_imap = true;
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let auth = saved_session(&mut env, dir.path(), USER, &hash_email(USER), "imap.example.com", 1143, false);
    let (status, _) = env.send("GET", "/api/auth/session", Some(&auth), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // One that is what sign-in gives comes back.
    let port = env.imap_port;
    let auth = saved_session(&mut env, dir.path(), OTHER, &hash_email(OTHER), "imap.example.com", port, false);
    let (status, body) = env.send("GET", "/api/auth/session", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A directory bound to its owner's custom server with `server-db bind-host`
/// (named by the login, from before the binding). Before: its sessions were
/// compared with the bound hash only and dropped at every restart. Now
/// kept.
#[tokio::test]
async fn a_session_in_a_bind_host_directory_survives_a_restart() {
    let mut env = Env::with(|c| {
        c.user_directory_command = None;
        c.allow_custom_mail_servers = true;
    })
    .await;
    let login = "erik@example.org";
    let plain = hash_email(login);
    provision_user_db(&env.data, &plain);
    crate::db::server::with_server_db(&env.services.server_db, {
        let plain = plain.clone();
        move |c| crate::db::server::bind_custom_host(c, &plain, login, "imap.example.org", 993, true, 1)
    })
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let auth = saved_session(&mut env, dir.path(), login, &plain, "imap.example.org", 993, true);
    let (status, body) = env.send("GET", "/api/auth/session", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// --- 7. An administrator signed in with a passwordless passkey -------------------

/// Before: a re-authentication with the password and a code upgraded only a
/// session signed in with the password alone, so one signed in with a
/// passwordless passkey (not two-step without passkey-only) could never
/// reach administration.
#[tokio::test]
async fn a_passkey_session_steps_up_with_password_and_code() {
    let env = Env::new().await;
    let admin = env.plain_session(ADMIN);
    env.services.store.set_auth_method(&admin.1, AuthMethod::Passkey);
    let secret = enrol_totp(&env, &hash_email(ADMIN));
    let (status, _) = env.send("GET", "/api/admin/users", Some(&admin), None).await;
    assert_ne!(status, StatusCode::OK);
    let reauth = serde_json::json!({ "password": PASSWORD, "totp_code": totp_now(&secret) });
    let (status, body) = env.send("POST", "/api/admin/reauth", Some(&admin), Some(reauth)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(env.services.store.auth_method_of(&admin.1), Some(AuthMethod::PasswordTotp));
    let (status, body) = env.send("GET", "/api/admin/users", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// --- 7b. An administrator of an untrusted SSO provider steps up locally ---------

/// Before: a password + second factor re-authentication of an OIDC session
/// replaced its auth_method with PasswordTotp while keeping the sealed SSO
/// marker. The session was then no longer found by the Dovecot introspection
/// check, the per-request link/provider check and SSO restrictions stopped
/// applying, and ssoProvider disappeared from the session.
#[tokio::test]
async fn an_untrusted_sso_admin_steps_up_locally_without_losing_the_sso_session() {
    let env = Env::new().await;
    crate::auth::oidc::init(&env.services.config).unwrap();
    let login = ADMIN;
    let hash = hash_email(login);
    let provider = crate::db::server::OidcProviderRecord {
        id: "example".into(),
        display_name: "Example".into(),
        issuer: "https://idp.example".into(),
        client_id: "client-id".into(),
        client_secret_sealed: None,
        redirect_uri: "https://mail.example.com/api/auth/oidc/example/callback".into(),
        scopes: "openid email profile".into(),
        enabled: true,
        trusted_admin_two_step: false,
        created_at: 1,
        updated_at: 1,
    };
    crate::db::server::with_server_db(&env.services.server_db, move |c| crate::db::server::save_oidc_provider(c, &provider))
        .await
        .unwrap();
    let link = crate::db::server::OidcLink {
        provider_id: "example".into(),
        issuer: "https://idp.example".into(),
        subject: "admin-subject".into(),
        user_hash: hash.clone(),
        login: login.into(),
        email: Some(login.into()),
        refresh_sealed: None,
        last_login_at: None,
    };
    crate::db::server::with_server_db(&env.services.server_db, move |c| crate::db::server::save_oidc_link(c, &link, 1))
        .await
        .unwrap();

    let store = &env.services.store;
    let browser_id = store.create_browser();
    let marker = crate::auth::oidc::encode_mail_secret("example", "https://idp.example", "admin-subject").unwrap();
    let endpoint = |host: &str, port| ServerEndpoint { host: host.to_string(), port, tls: false };
    let (token, account_id) = store.add_account_to_browser(
        &browser_id,
        login.to_string(),
        marker.clone(),
        hash.clone(),
        endpoint("imap.example.com", env.imap_port),
        endpoint("smtp.example.com", 587),
    );
    store.set_auth_method(&account_id, AuthMethod::Oidc);
    let session: Auth = (browser_id, account_id, token);
    let secret = enrol_totp(&env, &hash);

    let (status, body) = env.send("GET", "/api/admin/users", Some(&session), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "REAUTH_REQUIRED");

    let reauth = serde_json::json!({ "password": PASSWORD, "totp_code": totp_now(&secret) });
    let (status, body) = env.send("POST", "/api/admin/reauth", Some(&session), Some(reauth)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(env.services.store.auth_method_of(&session.1), Some(AuthMethod::Oidc), "the session stays an SSO session");
    assert_eq!(env.services.store.local_step_up_of(&session.1), Some(AuthMethod::PasswordTotp));

    let (status, body) = env.send("GET", "/api/admin/users", Some(&session), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = env.send("GET", "/api/auth/session", Some(&session), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["ssoProvider"], "example", "ssoProvider stays in the session");
    let (status, body) = env.send(
        "POST",
        "/api/mfa/passkey/register/complete",
        Some(&session),
        Some(serde_json::json!({ "nonce": "x", "credential": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "SSO_SESSION", "SSO restrictions still apply");

    let marker_ref = crate::auth::oidc::session_marker_ref(&marker);
    assert!(
        env.services.store.has_active_oidc_session_ref(&marker_ref),
        "the session still opens its mailbox in Dovecot introspection"
    );
    let (status, body) = env.send("GET", "/api/folders", Some(&session), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// --- 8. A failed move locks the user out --------------------------------------------

/// LOGIN_CASE=lower moves `Erik@`'s directory to the lower-case name at
/// sign-in. The move fails (here: DATA_DIR not writable). Before: the old
/// directory stayed marked deleted, and every later sign-in got 503 until
/// a restart. Now the mark is taken back and the next sign-in works.
#[tokio::test]
async fn a_failed_move_does_not_lock_the_user_out() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::with(|c| {
        c.user_directory_command = None;
        c.login_case = "lower".to_string();
    })
    .await;
    std::fs::remove_dir_all(std::path::Path::new(&env.data).join(hash_email(USER))).unwrap();
    let typed = hash_email("Erik@example.com");
    provision_user_db(&env.data, &typed);
    crate::users::record_login(&env.services.server_db, "Erik@example.com", &typed).await;
    let data = std::path::Path::new(&env.data);
    std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (failed, body) = env.login("Erik@example.com", PASSWORD, serde_json::json!({})).await;
    std::fs::set_permissions(data, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(failed, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(data.join(&typed).is_dir(), "not moved");
    let (status, body) = env.login("Erik@example.com", PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(data.join(hash_email(USER)).is_dir(), "moved now");
}

// --- 11. A browser id that is not ours ----------------------------------------------

/// `browser_id` is a key in the session store and goes back in Set-Cookie;
/// passwordless sign-in took any value. Its check is the one `login` uses.
#[test]
fn only_our_browser_ids_are_taken() {
    use crate::auth::session::SessionStore;
    let store = SessionStore::new(Duration::from_secs(60));
    assert!(SessionStore::valid_browser_id(&store.create_browser()));
    for bad in ["", "x; Path=/; Domain=evil.example", "../../etc", &"a".repeat(500)] {
        assert!(!SessionStore::valid_browser_id(bad), "{bad}");
    }
}

// --- 14. A second spelling's directory left behind by deluser ----------------------

/// `deluser` removed the directory sign-in used and forgot the login; the
/// directory of another spelling stayed, and at the next start the backfill
/// gave it back to the login (from its identity). A new user with the same
/// login then got the old user's data and two-step verification. Now it is
/// recorded as left behind: never attributed again, and sign-in refuses
/// until an administrator removes it.
#[tokio::test]
async fn a_directory_left_by_a_removed_login_is_never_a_new_users() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    let typed = hash_email("Erik@example.com");
    provision_user_db(&env.data, &typed);
    let conn = test_open_db(&env.data, &typed);
    crate::db::identities::create_identity(
        &conn,
        &crate::db::identities::CreateIdentity {
            email: "Erik@example.com".into(),
            display_name: String::new(),
            signature_html: String::new(),
            is_default: true,
        },
    )
    .unwrap();
    // Found at start from its identity (or recorded at an earlier sign-in).
    crate::users::login_case::backfill_logins(&env.data, &env.services.server_db).await.unwrap();
    // `rave-stack deluser erik@example.com`: user-dirs lists both...
    let dirs = crate::users::login_case::existing_dirs(&env.services.config, &env.services.server_db, USER).await.unwrap();
    assert!(dirs.contains(&typed) && dirs.contains(&hash_email(USER)), "{dirs:?}");
    // ...an older script removed only the one sign-in used, then forgot the login.
    std::fs::remove_dir_all(std::path::Path::new(&env.data).join(hash_email(USER))).unwrap();
    let args = ["forget".to_string(), USER.to_string()];
    assert_eq!(crate::users::server_db_cli(&env.services.config, &args).await, 0);
    let (recorded, _) = crate::users::login_case::backfill_logins(&env.data, &env.services.server_db).await.unwrap();
    assert_eq!(recorded, 0, "not given back to the login");
    for login in [USER, "Erik@example.com"] {
        let (status, body) = env.login(login, PASSWORD, serde_json::json!({})).await;
        assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "ACCOUNT_NEEDS_ADMIN"), "{login}: {body}");
    }
    std::fs::remove_dir_all(std::path::Path::new(&env.data).join(&typed)).unwrap();
    let (status, body) = env.login(USER, PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "removed: a new user starts afresh: {body}");
    let (status, body) = env.login("Erik@example.com", PASSWORD, serde_json::json!({ "browser_id": "x" })).await;
    assert_eq!(status, StatusCode::CREATED, "and keeps signing in: {body}");
}

/// A new user of a removed login gets a directory of the same name as the
/// one left behind (removed since). The left-behind mark went only when the
/// sign-in was recorded, after the directory was made: when that record
/// failed, the next sign-in found the new user's own directory "left
/// behind" and refused (`ACCOUNT_NEEDS_ADMIN`). Now the mark goes before the
/// directory is made, and the record is one transaction.
#[tokio::test]
async fn a_new_users_directory_is_not_left_behind_when_the_record_fails() {
    let env = Env::with(|c| c.user_directory_command = None).await;
    let lower = hash_email(USER);
    let data = std::path::Path::new(&env.data);
    crate::users::record_login(&env.services.server_db, USER, &lower).await;
    // The login removed while its directory stayed: recorded as left behind.
    let args = ["forget".to_string(), USER.to_string()];
    assert_eq!(crate::users::server_db_cli(&env.services.config, &args).await, 0);
    let server_db = env.services.server_db.clone();
    let orphaned = move |h: String| {
        let server_db = server_db.clone();
        async move { crate::db::server::with_server_db(&server_db, move |c| crate::db::server::is_orphaned(c, &h)).await.unwrap() }
    };
    assert!(orphaned(lower.clone()).await);
    std::fs::remove_dir_all(data.join(&lower)).unwrap();
    // Recording the sign-in fails (a stand-in for a busy or broken server database).
    crate::db::server::with_server_db(&env.services.server_db, |c| {
        c.execute_batch("CREATE TRIGGER fail_users BEFORE INSERT ON users BEGIN SELECT RAISE(ABORT, 'injected'); END;")
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    let (status, body) = env.login(USER, PASSWORD, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(data.join(&lower).is_dir());
    assert!(!orphaned(lower.clone()).await, "the new directory is the new user's");
    let (status, body) = env.login(USER, PASSWORD, serde_json::json!({ "browser_id": "x" })).await;
    assert_eq!(status, StatusCode::CREATED, "and keeps signing in: {body}");
}
