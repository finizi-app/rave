//! COOKIE_SECURE (routes::secure_cookies) and the first-run page
//! (routes/setup.rs), through the real router: the sign-in's fake IMAP
//! server (`second_factor::Env`) and a user directory helper that keeps its
//! users in a file next to it.

use super::second_factor::{Env, PASSWORD};
use super::*;
use std::os::unix::fs::PermissionsExt;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A request from `ip` with `headers`; the status, the Set-Cookie values and
/// the JSON body.
async fn request(
    app: &Router,
    ip: &str,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    cookie: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, Vec<String>, serde_json::Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-requested-with", "XMLHttpRequest")
        .header("content-type", "application/json");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    if let Some(c) = cookie {
        req = req.header("cookie", c);
    }
    let mut req = req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string()))).unwrap();
    let addr: std::net::IpAddr = ip.parse().unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(addr, 40000)));
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let cookies = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, cookies, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn is_secure(cookie: &str) -> bool {
    cookie.split(';').any(|a| a.trim().eq_ignore_ascii_case("secure"))
}

/// Sign in as the test user from `ip` with `headers`: the cookies set.
async fn sign_in(env: &Env, ip: &str, headers: &[(&str, &str)]) -> Vec<String> {
    let body = serde_json::json!({
        "email": super::second_factor::USER, "password": PASSWORD,
        "imap_host": "imap.example.com", "imap_port": env.imap_port, "imap_tls": false,
    });
    let (status, cookies, body) = request(&env.app, ip, "POST", "/api/auth/login", headers, None, Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(cookies.len(), 2, "browser and session cookie: {cookies:?}");
    cookies
}

/// Every cookie of a sign-in is Secure (or none is), and the rest of the
/// attributes are as always.
async fn sign_in_secure(env: &Env, ip: &str, headers: &[(&str, &str)]) -> bool {
    let cookies = sign_in(env, ip, headers).await;
    for c in &cookies {
        assert!(c.contains("SameSite=Strict"), "{c}");
        assert!(c.contains("Path=/"), "{c}");
    }
    assert!(cookies.iter().any(|c| c.starts_with("rav_session_") && c.contains("HttpOnly")), "{cookies:?}");
    let secure: Vec<bool> = cookies.iter().map(|c| is_secure(c)).collect();
    assert!(secure.iter().all(|s| *s == secure[0]), "all cookies alike: {cookies:?}");
    secure[0]
}

// ---------------------------------------------------------------------------
// COOKIE_SECURE
// ---------------------------------------------------------------------------

/// The decision itself, per mode and header.
#[test]
fn secure_cookies_per_mode_and_header() {
    let mut config = crate::config::AppConfig::test_defaults();
    let h = |pairs: &[(&str, &str)]| {
        let mut m = axum::http::HeaderMap::new();
        for (k, v) in pairs {
            m.append(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        m
    };
    let secure = |c: &AppConfig, trusted: bool, pairs: &[(&str, &str)]| crate::routes::secure_cookies(c, trusted, &h(pairs));

    // auto (the default)
    assert_eq!(config.cookie_secure, "auto");
    assert!(!secure(&config, false, &[]), "plain http on the LAN");
    assert!(!secure(&config, true, &[("x-forwarded-proto", "http")]));
    assert!(!secure(&config, false, &[("origin", "http://192.168.1.10:3011")]));
    assert!(!secure(&config, false, &[("referer", "http://192.168.1.10:3011/mail")]));
    assert!(secure(&config, true, &[("x-forwarded-proto", "https")]), "trusted proxy says https");
    assert!(secure(&config, true, &[("x-forwarded-proto", "HTTPS")]));
    assert!(secure(&config, true, &[("x-forwarded-proto", "https, http")]), "a chain of proxies");
    assert!(secure(&config, true, &[("forwarded", "for=192.0.2.1;proto=https;host=mail.example.com")]));
    assert!(secure(&config, true, &[("forwarded", "for=192.0.2.1, for=10.0.0.1;proto=\"https\"")]));
    assert!(!secure(&config, true, &[("forwarded", "for=192.0.2.1;proto=http")]));
    // Upgrade only: a forwarded https from a peer outside TRUSTED_PROXIES
    // still makes the cookie Secure (harmless; never a downgrade).
    assert!(secure(&config, false, &[("x-forwarded-proto", "https")]));
    // The page is https, whatever a proxy says.
    assert!(secure(&config, true, &[("x-forwarded-proto", "http"), ("origin", "https://mail.example.com")]));
    assert!(secure(&config, false, &[("referer", "https://mail.example.com/mail")]));
    // The public address is https: always.
    config.webauthn_rp_origin = Some("https://mail.example.com".into());
    assert!(secure(&config, false, &[]));
    assert!(secure(&config, true, &[("x-forwarded-proto", "http")]));
    config.webauthn_rp_origin = Some("http://192.168.1.10:3011".into());
    assert!(!secure(&config, false, &[]));

    // true: always; false: never.
    config.cookie_secure = "true".into();
    assert!(secure(&config, false, &[]));
    assert!(secure(&config, true, &[("x-forwarded-proto", "http")]));
    config.cookie_secure = "false".into();
    assert!(!secure(&config, true, &[("x-forwarded-proto", "https"), ("origin", "https://mail.example.com")]));
    config.cookie_secure = " Auto ".into();
    assert_eq!(config.cookie_secure_mode(), crate::config::CookieSecure::Auto);

    // Anything else stops the server, and means Secure until then.
    config.cookie_secure = "yes".into();
    assert!(config.check_cookie_secure().is_err());
    assert!(secure(&config, false, &[]));
    for ok in ["auto", "true", "false", "TRUE"] {
        config.cookie_secure = ok.into();
        assert!(config.check_cookie_secure().is_ok(), "{ok}");
    }
}

/// ENVIRONMENT no longer decides: development over https is Secure,
/// production over plain http is not (with auto).
#[tokio::test]
async fn environment_does_not_decide_the_flag() {
    let env = Env::with(|c| c.environment = "production".into()).await;
    assert!(!sign_in_secure(&env, "192.168.1.20", &[]).await, "production over plain http (auto)");
    let env = Env::with(|c| c.environment = "development".into()).await;
    assert!(sign_in_secure(&env, "192.168.1.20", &[("origin", "https://mail.example.com")]).await);
}

/// The sign-in's cookies per mode and per proxy header.
#[tokio::test]
async fn sign_in_cookies_follow_cookie_secure() {
    let env = Env::with(|c| c.trusted_proxies = "127.0.0.1/32".into()).await;
    assert!(!sign_in_secure(&env, "192.168.1.20", &[]).await, "plain http on the LAN");
    assert!(sign_in_secure(&env, "127.0.0.1", &[("x-forwarded-proto", "https"), ("x-forwarded-for", "203.0.113.9")]).await);
    assert!(!sign_in_secure(&env, "127.0.0.1", &[("x-forwarded-proto", "http"), ("x-forwarded-for", "203.0.113.9")]).await);
    assert!(sign_in_secure(&env, "192.168.1.21", &[("x-forwarded-proto", "https")]).await, "never a downgrade");
    assert!(sign_in_secure(&env, "192.168.1.22", &[("origin", "https://mail.example.com")]).await);

    let env = Env::with(|c| c.cookie_secure = "true".into()).await;
    assert!(sign_in_secure(&env, "192.168.1.20", &[]).await);
    let env = Env::with(|c| c.cookie_secure = "false".into()).await;
    assert!(!sign_in_secure(&env, "192.168.1.20", &[("x-forwarded-proto", "https")]).await);
    let env = Env::with(|c| c.webauthn_rp_origin = Some("https://mail.example.com".into())).await;
    assert!(sign_in_secure(&env, "192.168.1.20", &[]).await, "the public address is https");
}

/// Signing out, and the account list clearing stale cookies, follow the
/// same rule as the sign-in.
#[tokio::test]
async fn clearing_cookies_follow_cookie_secure() {
    let env = Env::new().await;
    let cookies = sign_in(&env, "192.168.1.20", &[]).await;
    let jar: String = cookies.iter().map(|c| c.split(';').next().unwrap()).collect::<Vec<_>>().join("; ");
    let account = cookies.iter().find_map(|c| c.strip_prefix("rav_session_")?.split('=').next()).unwrap().to_string();
    let headers = [("origin", "https://mail.example.com"), ("x-active-account", account.as_str())];
    let (status, cleared, _) =
        request(&env.app, "192.168.1.20", "POST", "/api/auth/logout", &headers, Some(&jar), Some(serde_json::json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(cleared.len() >= 2, "{cleared:?}");
    assert!(cleared.iter().all(|c| is_secure(c) && c.contains("Max-Age=0")), "{cleared:?}");

    // A browser the server does not know: its cookie is cleared, over plain http without Secure.
    let (_, cleared, _) = request(&env.app, "192.168.1.20", "GET", "/api/auth/accounts", &[], Some("rav_browser=unknown-browser-id"), None).await;
    assert!(cleared.iter().all(|c| !is_secure(c)) && !cleared.is_empty(), "{cleared:?}");
    let (_, cleared, _) = request(
        &env.app,
        "192.168.1.20",
        "GET",
        "/api/auth/accounts",
        &[("referer", "https://mail.example.com/")],
        Some("rav_browser=unknown-browser-id"),
        None,
    )
    .await;
    assert!(cleared.iter().all(|c| is_secure(c)) && !cleared.is_empty(), "{cleared:?}");
}

/// The account list re-issues the browser cookie HttpOnly, and a missing or
/// another browser's session token only clears the cookie (never signs the
/// account out), while a cookie browser id wins over the login body.
#[tokio::test]
async fn list_accounts_reissues_the_cookie_and_does_not_remove_accounts() {
    let env = Env::new().await;
    let store = &env.services.store;
    let browser_a = store.create_browser();
    let browser_b = store.create_browser();
    let endpoint = || ServerEndpoint { host: "imap.example.com".into(), port: 993, tls: true };
    let (token_a, account_a) = store.add_account_to_browser(
        &browser_a,
        super::second_factor::USER.into(),
        PASSWORD.into(),
        crate::auth::user_data::hash_email(super::second_factor::USER),
        endpoint(),
        endpoint(),
    );
    let (token_b, account_b) = store.add_account_to_browser(
        &browser_b,
        super::second_factor::OTHER.into(),
        PASSWORD.into(),
        crate::auth::user_data::hash_email(super::second_factor::OTHER),
        endpoint(),
        endpoint(),
    );

    // A valid token for this browser: the account is listed and the cookie is
    // re-issued HttpOnly.
    let cookie = format!("rav_browser={browser_a}; rav_session_{account_a}={token_a}");
    let (status, cookies, body) = request(&env.app, "127.0.0.1", "GET", "/api/auth/accounts", &[], Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accounts"].as_array().unwrap().len(), 1, "{body}");
    assert!(
        cookies.iter().any(|c| c.starts_with(&format!("rav_browser={browser_a};")) && c.contains("HttpOnly")),
        "{cookies:?}"
    );

    // Another browser's token presented with this browser id: refused, but
    // neither account is removed from the server.
    let cookie = format!("rav_browser={browser_a}; rav_session_{account_b}={token_b}");
    let (status, cookies, body) = request(&env.app, "127.0.0.1", "GET", "/api/auth/accounts", &[], Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["accounts"].as_array().unwrap().is_empty(), "{body}");
    assert!(cookies.iter().any(|c| c.starts_with(&format!("rav_session_{account_b}=")) && c.contains("Max-Age=0")), "{cookies:?}");
    assert!(store.get_account_session(&browser_a, &account_a, &token_a).is_some());
    assert!(store.get_account_session(&browser_b, &account_b, &token_b).is_some());
}

#[tokio::test]
async fn login_prefers_the_browser_cookie_over_the_body() {
    let env = Env::new().await;
    let existing = env.services.store.create_browser();
    let body = serde_json::json!({
        "email": super::second_factor::OTHER, "password": PASSWORD,
        "imap_host": "imap.example.com", "imap_port": env.imap_port, "imap_tls": false,
        "browser_id": "body-browser-id",
    });
    let cookie = format!("rav_browser={existing}");
    let (status, cookies, body) = request(&env.app, "127.0.0.1", "POST", "/api/auth/login", &[], Some(&cookie), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(cookies.iter().any(|c| c.starts_with(&format!("rav_browser={existing};")) && c.contains("HttpOnly")), "{cookies:?}");
    assert_eq!(env.services.store.get_browser_accounts(&existing).len(), 1);
    assert!(!env.services.store.browser_exists("body-browser-id"));
}

// ---------------------------------------------------------------------------
// First-run setup
// ---------------------------------------------------------------------------

/// A user directory helper keeping its users in `users` next to it (one
/// login per line). `add` writes the user and then waits, as the real one
/// does (for Dovecot to see the file): `add-sleep` next to it says how long
/// (0.3 s), `add-exit` with which code it then exits, and `add-fail` makes
/// it fail before writing. Every `list` adds a line to `list-calls`.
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
case "$in" in
  *'"op":"list"'*)
    echo x >> '{d}/list-calls'
    printf '{{"users":['
    sep=''
    while read -r u; do printf '%s{{"username":"%s"}}' "$sep" "$u"; sep=','; done < "$f"
    printf ']}}\n'
    ;;
  *'"op":"add"'*)
    u=$(printf '%s' "$in" | sed -n 's/.*"username":"\([^"]*\)".*/\1/p')
    if grep -qx "$u" "$f"; then exit 4; fi
    if [ -e '{d}/add-fail' ]; then exit 3; fi
    echo "$u" >> "$f"
    sleep "$(cat '{d}/add-sleep' 2>/dev/null || echo 0.3)"
    exit "$(cat '{d}/add-exit' 2>/dev/null || echo 0)"
    ;;
esac
exit 0
"#,
            f = file.display(),
            d = dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    helper.to_string_lossy().into_owned()
}

fn listed(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("users")).unwrap().lines().map(str::to_string).collect()
}

/// An Env whose user directory has `users`, and RAVE_ADMINS empty.
async fn setup_env(users: &[&str], change: impl FnOnce(&mut AppConfig)) -> (Env, TempDir) {
    let dir = TempDir::new().unwrap();
    let helper = directory_helper(dir.path(), users);
    let env = Env::with(|c| {
        c.user_directory_command = Some(helper);
        c.rave_admins = String::new();
        change(c);
    })
    .await;
    (env, dir)
}

async fn status(env: &Env) -> serde_json::Value {
    let (s, _, body) = request(&env.app, "192.168.1.30", "GET", "/api/setup", &[], None, None).await;
    assert_eq!(s, StatusCode::OK);
    body
}

async fn create(env: &Env, ip: &str, code: &str, login: &str, password: &str) -> (StatusCode, serde_json::Value) {
    let body = serde_json::json!({ "code": code, "login": login, "password": password });
    let (s, _, body) = request(&env.app, ip, "POST", "/api/setup", &[], None, Some(body)).await;
    (s, body)
}

const NEW_PASSWORD: &str = "a long new password";

/// The whole way: shown while there are no users, the code required, the
/// administrator made (also in the directory), then gone for good.
#[tokio::test]
async fn the_first_administrator_is_made_once() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    let st = status(&env).await;
    assert_eq!(st["needed"], true);
    assert_eq!(st["passwordMinLength"], 8);
    let code = env.services.admin.first_run.code().to_string();
    assert_eq!(code.len(), 24, "20 characters in groups of four: {code}");

    // No code, a wrong one: refused, nobody made.
    let (s, body) = create(&env, "192.168.1.31", "", "anna@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("SETUP_CODE_INVALID")));
    let (s, _) = create(&env, "192.168.1.31", "abcd-efgh-jkmn-pqrs-tuvw", "anna@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(listed(dir.path()).is_empty());
    // The password rules, and a login the directory could not keep.
    let (s, body) = create(&env, "192.168.1.32", &code, "anna@example.com", "short").await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("INVALID_NEW_PASSWORD")));
    let (s, body) = create(&env, "192.168.1.32", &code, "an na@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("INVALID_LOGIN")));
    assert!(listed(dir.path()).is_empty());

    // The code as pasted: spaces around, upper case.
    let pasted = format!("  {}  ", code.to_uppercase());
    let (s, body) = create(&env, "192.168.1.33", &pasted, " Anna@Example.com ", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(body["login"], "anna@example.com");
    assert_eq!(listed(dir.path()), vec!["anna@example.com"]);
    assert!(env.services.config.is_admin("anna@example.com"), "administrator while RAVE_ADMINS is empty");
    assert!(!env.services.db_pool_manager.flags().must_change("anna@example.com"), "chose their own password");
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(std::path::Path::new(&env.data).join(crate::routes::setup::MARKER)).unwrap()).unwrap();
    assert_eq!(marker["login"], "anna@example.com");

    // Gone: not shown, and the same code makes nobody else.
    assert_eq!(status(&env).await["needed"], false);
    let (s, body) = create(&env, "192.168.1.34", &code, "eve@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::GONE, Some("SETUP_CLOSED")));
    // Also when the users are gone again: the marker keeps it closed.
    std::fs::write(dir.path().join("users"), "").unwrap();
    assert_eq!(status(&env).await["needed"], false);
    let (s, _) = create(&env, "192.168.1.35", &code, "eve@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::GONE);
    assert!(listed(dir.path()).is_empty());

    // After a restart: still closed, still the administrator.
    let config = (*env.services.config).clone();
    config.first_admin.set(None);
    crate::routes::setup::load(&config);
    assert!(config.is_admin("anna@example.com"));
    // RAVE_ADMINS, once set, alone names the administrators.
    let mut config = config;
    config.rave_admins = "bob@example.com".into();
    assert!(!config.is_admin("anna@example.com") && config.is_admin("bob@example.com"));
}

/// A server with users never shows the page, and closes it for good.
#[tokio::test]
async fn not_while_there_are_users() {
    let (env, dir) = setup_env(&["erik@example.com"], |_| {}).await;
    assert_eq!(status(&env).await["needed"], false);
    let code = env.services.admin.first_run.code().to_string();
    let (s, body) = create(&env, "192.168.1.40", &code, "eve@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::GONE, Some("SETUP_CLOSED")));
    assert_eq!(listed(dir.path()), vec!["erik@example.com"]);
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(std::path::Path::new(&env.data).join(crate::routes::setup::MARKER)).unwrap()).unwrap();
    assert!(marker["login"].is_null(), "closed without an administrator: {marker}");
    assert!(!env.services.config.is_admin("eve@example.com"));
}

/// Two requests at once (each with the right code, from two addresses):
/// exactly one administrator.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_requests_at_once_make_one_administrator() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    assert_eq!(status(&env).await["needed"], true);
    let code = env.services.admin.first_run.code().to_string();
    let logins = ["anna@example.com", "bob@example.com", "carol@example.com", "dave@example.com"];
    let results = futures::future::join_all(
        logins.iter().enumerate().map(|(n, login)| {
            let (env, code) = (&env, code.clone());
            async move { create(env, &format!("192.168.1.{}", 50 + n), &code, login, NEW_PASSWORD).await.0 }
        }),
    )
    .await;
    assert_eq!(results.iter().filter(|s| **s == StatusCode::CREATED).count(), 1, "{results:?}");
    assert!(results.iter().all(|s| *s == StatusCode::CREATED || *s == StatusCode::GONE), "{results:?}");
    let users = listed(dir.path());
    assert_eq!(users.len(), 1, "{users:?}");
    let admins: Vec<_> = logins.iter().filter(|l| env.services.config.is_admin(l)).collect();
    assert_eq!(admins, vec![&users[0].as_str()]);
}

/// With RAVE_ADMINS set, the page makes only a login it names.
#[tokio::test]
async fn with_rave_admins_only_a_named_login() {
    let (env, dir) = setup_env(&[], |c| c.rave_admins = "boss@example.com".into()).await;
    let code = env.services.admin.first_run.code().to_string();
    let (s, body) = create(&env, "192.168.1.60", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("SETUP_LOGIN_NOT_ADMIN")));
    let (s, _) = create(&env, "192.168.1.60", &code, "boss@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(listed(dir.path()), vec!["boss@example.com"]);
    assert!(env.services.config.is_admin("boss@example.com"));
    // An administrator through RAVE_ADMINS: the marker names nobody, so
    // emptying RAVE_ADMINS later makes no one an administrator by it.
    assert!(marker(&env)["login"].is_null(), "{}", marker(&env));
    assert_eq!(env.services.config.first_admin.get(), None);
}

/// LOGIN_REQUIRE_ADDRESS: the login must be an address.
#[tokio::test]
async fn login_require_address_applies() {
    let (env, _dir) = setup_env(&[], |c| c.login_require_address = true).await;
    assert_eq!(status(&env).await["loginRequireAddress"], true);
    let code = env.services.admin.first_run.code().to_string();
    let (s, body) = create(&env, "192.168.1.61", &code, "admin", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("LOGIN_NOT_ADDRESS")));
}

/// Never in the demo, and not without a user directory.
#[tokio::test]
async fn never_in_the_demo_or_without_a_directory() {
    let (env, dir) = setup_env(&[], |c| c.demo.mode = true).await;
    assert_eq!(status(&env).await["needed"], false);
    let code = env.services.admin.first_run.code().to_string();
    let (s, _) = create(&env, "192.168.1.70", &code, "anna@example.com", NEW_PASSWORD).await;
    // The demo's own guard, or the page's: refused either way.
    assert!(matches!(s, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "{s}");
    assert!(listed(dir.path()).is_empty());

    let env = Env::with(|c| {
        c.user_directory_command = None;
        c.rave_admins = String::new();
    })
    .await;
    assert_eq!(status(&env).await["needed"], false);
    let code = env.services.admin.first_run.code().to_string();
    let (s, _) = create(&env, "192.168.1.71", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// Without the CSRF header (a form on another site): refused before anything.
#[tokio::test]
async fn needs_the_csrf_header() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    let code = env.services.admin.first_run.code().to_string();
    let body = serde_json::json!({ "code": code, "login": "anna@example.com", "password": NEW_PASSWORD });
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/setup")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo("192.168.1.80:40000".parse::<std::net::SocketAddr>().unwrap()));
    let response = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(listed(dir.path()).is_empty());
}

fn marker(env: &Env) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(std::path::Path::new(&env.data).join(crate::routes::setup::MARKER)).unwrap()).unwrap()
}

/// The status check while the page is making the administrator: the helper
/// has written the user and still waits (as the real one does for Dovecot).
/// Before: a check in that gap saw a user, wrote a marker without an
/// administrator, and the page's own marker was dropped; after a restart
/// nobody was administrator. Now the check waits for the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_status_check_during_the_addition_does_not_close_without_the_administrator() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    std::fs::write(dir.path().join("add-sleep"), "1").unwrap();
    let code = env.services.admin.first_run.code().to_string();
    let post = create(&env, "192.168.1.90", &code, "anna@example.com", NEW_PASSWORD);
    let flood = async {
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = request(&env.app, "192.168.1.91", "GET", "/api/setup", &[], None, None).await;
        }
    };
    let ((s, body), ()) = tokio::join!(post, flood);
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(marker(&env)["login"], "anna@example.com");
    let config = (*env.services.config).clone();
    config.first_admin.set(None);
    crate::routes::setup::load(&config);
    assert!(config.is_admin("anna@example.com"), "still the administrator after a restart");
}

/// The helper wrote the user and then failed (killed at its timeout, say):
/// the list has the login, so it was made, and the marker names them.
#[tokio::test]
async fn a_helper_failing_after_writing_the_user_still_makes_the_administrator() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    std::fs::write(dir.path().join("add-exit"), "3").unwrap();
    let code = env.services.admin.first_run.code().to_string();
    let (s, body) = create(&env, "192.168.1.92", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(marker(&env)["login"], "anna@example.com");
    assert!(env.services.config.is_admin("anna@example.com"));
}

/// The helper failed before writing anything: an error, and the page stays.
#[tokio::test]
async fn a_helper_failing_before_writing_leaves_the_page_open() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    std::fs::write(dir.path().join("add-fail"), "").unwrap();
    let code = env.services.admin.first_run.code().to_string();
    let (s, body) = create(&env, "192.168.1.93", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::INTERNAL_SERVER_ERROR, Some("USER_DIRECTORY_FAILED")));
    assert!(listed(dir.path()).is_empty());
    assert_eq!(status(&env).await["needed"], true);
    std::fs::remove_file(dir.path().join("add-fail")).unwrap();
    let (s, _) = create(&env, "192.168.1.93", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::CREATED);
}

/// The marker cannot be written: the user is made, the answer says so and
/// how to keep them administrator (RAVE_ADMINS); until a restart they are.
#[tokio::test]
async fn a_marker_that_cannot_be_written_is_reported() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    // The temporary file's name taken by a directory: the write fails.
    std::fs::create_dir(std::path::Path::new(&env.data).join(format!("{}.tmp", crate::routes::setup::MARKER))).unwrap();
    let code = env.services.admin.first_run.code().to_string();
    let (s, body) = create(&env, "192.168.1.94", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!((s, body["error"]["code"].as_str()), (StatusCode::INTERNAL_SERVER_ERROR, Some("SETUP_RECORD_FAILED")));
    assert_eq!(body["error"]["detail"], "anna@example.com");
    assert!(body["error"]["message"].as_str().unwrap().contains("RAVE_ADMINS=anna@example.com"), "{body}");
    assert_eq!(listed(dir.path()), vec!["anna@example.com"]);
    assert!(env.services.config.is_admin("anna@example.com"));
    assert_eq!(status(&env).await["needed"], false);
    let (s, _) = create(&env, "192.168.1.95", &code, "eve@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::GONE);
}

/// The status check runs the helper at most once per few seconds.
#[tokio::test]
async fn the_status_check_keeps_the_answer_a_few_seconds() {
    let (env, dir) = setup_env(&[], |_| {}).await;
    for _ in 0..10 {
        assert_eq!(status(&env).await["needed"], true);
    }
    let calls = std::fs::read_to_string(dir.path().join("list-calls")).unwrap().lines().count();
    assert_eq!(calls, 1);
    // Making the administrator does not trust the kept answer: it lists again.
    let code = env.services.admin.first_run.code().to_string();
    let (s, _) = create(&env, "192.168.1.96", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(std::fs::read_to_string(dir.path().join("list-calls")).unwrap().lines().count() > calls);
}

/// The first administrator deleted under Administration → Users: the marker
/// no longer names them, so a later user of that login is not made
/// administrator by RAVE_ADMINS being emptied.
#[tokio::test]
async fn a_deleted_first_administrator_is_forgotten() {
    let (env, _dir) = setup_env(&[], |_| {}).await;
    let code = env.services.admin.first_run.code().to_string();
    let (s, _) = create(&env, "192.168.1.97", &code, "anna@example.com", NEW_PASSWORD).await;
    assert_eq!(s, StatusCode::CREATED);
    let config = &env.services.config;
    crate::routes::setup::forget_admin(config, "bob@example.com");
    assert!(config.is_admin("anna@example.com"), "someone else's deletion changes nothing");
    crate::routes::setup::forget_admin(config, "Anna@example.com");
    assert!(!config.is_admin("anna@example.com"));
    assert!(marker(&env)["login"].is_null());
    let reloaded = (**config).clone();
    crate::routes::setup::load(&reloaded);
    assert!(!reloaded.is_admin("anna@example.com"));
    assert_eq!(status(&env).await["needed"], false, "still closed");
}
