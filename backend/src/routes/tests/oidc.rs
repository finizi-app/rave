//! OIDC SSO provider administration and linking routes: authorization, admin
//! log, provider changes clearing links, successful linking, callback failures,
//! unlink, cookie attributes and DEMO_MODE.

use super::*;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

struct Env {
    app: Router,
    config: Arc<AppConfig>,
    server_db: Arc<crate::db::server::ServerDb>,
    store: Arc<SessionStore>,
    account_id: String,
    db_pool_manager: Arc<crate::db::pool::DbPoolManager>,
    admin: Arc<crate::routes::admin::AdminState>,
    smtp: Arc<MockSmtpClient>,
    session: Vec<(&'static str, String)>,
    t: TestEnv,
}

async fn env_full(config: fn(&mut AppConfig), reauth: bool, admin: bool) -> Env {
    let mut t = TestEnv::builder("alice@example.com")
        .config(|c| {
            c.user_directory_command = Some("true".into());
            c.allow_custom_mail_servers = false;
            c.rave_admins = if admin { "alice@example.com".into() } else { "other@example.com".into() };
            c.rave_admin_require_2fa = false;
            // The local mock provider runs on 127.0.0.1 over http; production
            // has no implicit loopback allowance.
            c.oidc_allowed_private_hosts = "127.0.0.1/32".into();
        })
        .config(config)
        .build();
    crate::auth::oidc::init(&t.services.config).unwrap();
    let account_id = t.auth.1.clone();
    if reauth {
        t.services.admin.stamp_ago(&account_id, std::time::Duration::from_secs(1));
    }
    let smtp = Arc::new(MockSmtpClient::new());
    t.services.smtp_client = smtp.clone();
    let app = create_router(t.services.clone());
    let s = &t.services;
    let (config, server_db, store, db_pool_manager, admin) =
        (s.config.clone(), s.server_db.clone(), s.store.clone(), s.db_pool_manager.clone(), s.admin.clone());
    Env { app, config, server_db, store, account_id, db_pool_manager, admin, smtp, session: t.auth_headers(), t }
}

async fn env_with(config: fn(&mut AppConfig)) -> Env {
    env_full(config, true, true).await
}

async fn env() -> Env {
    env_with(|_| {}).await
}

async fn env_no_reauth() -> Env {
    env_full(|_| {}, false, true).await
}

async fn env_non_admin() -> Env {
    env_full(|_| {}, true, false).await
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    session: &[(&'static str, String)],
    body: Option<Value>,
) -> Answer {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-requested-with", "XMLHttpRequest");
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    for (k, v) in session {
        req = req.header(*k, v);
    }
    let body = body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty);
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    Answer { status, headers, json: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
}

fn provider_payload(id: &str, name: &str, issuer: &str, secret: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "issuer": issuer,
        "clientId": "client-id",
        "clientSecret": secret,
        "redirectUri": format!("https://mail.example.com/api/auth/oidc/{id}/callback"),
        "scopes": "openid email profile",
        "enabled": true
    })
}

async fn create_provider(e: &Env, id: &str, issuer: &str) -> Answer {
    call(
        &e.app,
        "POST",
        "/api/admin/sso/providers",
        &e.session,
        Some(provider_payload(id, "Example", issuer, "secret")),
    )
    .await
}

fn header_cookie(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("set-cookie")?.to_str().ok()?;
    Some(raw.split(';').next()?.trim().to_string())
}

fn with_flow_cookie(session: &[(&'static str, String)], flow_cookie: &str) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = session.to_vec();
    if let Some((_, cookie)) = out.iter_mut().find(|(k, _)| *k == "cookie") {
        cookie.push_str("; ");
        cookie.push_str(flow_cookie);
    } else {
        out.push(("cookie", flow_cookie.to_string()));
    }
    out
}

fn query_param(url: &str, name: &str) -> Option<String> {
    url::Url::parse(url).ok()?.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

#[derive(Clone)]
struct MockIdp {
    issuer: String,
    key: Arc<jsonwebtoken::EncodingKey>,
    nonce: Arc<Mutex<Option<String>>>,
    extra: Arc<Mutex<Value>>,
    userinfo: Arc<Mutex<Value>>,
    token_override: Arc<Mutex<Option<String>>>,
}

impl MockIdp {
    fn set_nonce(&self, nonce: &str) {
        *self.nonce.lock().unwrap() = Some(nonce.to_string());
    }
    fn set_extra(&self, extra: Value) {
        *self.extra.lock().unwrap() = extra;
    }
    fn set_token_override(&self, token: Option<String>) {
        *self.token_override.lock().unwrap() = token;
    }
    fn set_userinfo(&self, userinfo: Value) {
        *self.userinfo.lock().unwrap() = userinfo;
    }
}

async fn mock_idp() -> MockIdp {
    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use crate::auth::oidc::tests::{TEST_E, TEST_N, TEST_PRIVATE_PEM};

    #[derive(Clone)]
    struct StateIdp {
        idp: MockIdp,
    }

    fn sign(idp: &MockIdp) -> String {
        let now = crate::auth::oidc::now();
        let mut claims = json!({
            "iss": idp.issuer,
            "sub": "alice-subject",
            "aud": "client-id",
            "exp": now + 3600,
            "iat": now,
        });
        if let Some(n) = idp.nonce.lock().unwrap().clone() {
            claims["nonce"] = json!(n);
        }
        if let Some(extra) = idp.extra.lock().unwrap().as_object() {
            for (k, v) in extra {
                claims[k] = v.clone();
            }
        }
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("test-key".into());
        jsonwebtoken::encode(&header, &claims, &idp.key).unwrap()
    }

    async fn discovery(State(s): State<StateIdp>) -> Json<Value> {
        Json(json!({
            "issuer": s.idp.issuer,
            "authorization_endpoint": format!("{}/authorize", s.idp.issuer),
            "token_endpoint": format!("{}/token", s.idp.issuer),
            "jwks_uri": format!("{}/jwks", s.idp.issuer),
            "userinfo_endpoint": format!("{}/userinfo", s.idp.issuer),
        }))
    }

    async fn jwks() -> Json<Value> {
        Json(json!({"keys": [{
            "kty": "RSA", "kid": "test-key", "use": "sig", "alg": "RS256",
            "n": TEST_N, "e": TEST_E
        }]}))
    }

    async fn token(State(s): State<StateIdp>, _body: String) -> Json<Value> {
        let id_token = s.idp.token_override.lock().unwrap().clone().unwrap_or_else(|| sign(&s.idp));
        Json(json!({
            "access_token": "access-token",
            "id_token": id_token,
            "refresh_token": "refresh-1",
            "token_type": "Bearer",
            "expires_in": 3600
        }))
    }

    async fn userinfo(State(s): State<StateIdp>) -> Json<Value> {
        Json(s.idp.userinfo.lock().unwrap().clone())
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issuer = format!("http://{addr}");
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(TEST_PRIVATE_PEM.as_bytes()).unwrap();
    let idp = MockIdp {
        issuer: issuer.clone(),
        key: Arc::new(key),
        nonce: Arc::new(Mutex::new(None)),
        extra: Arc::new(Mutex::new(json!({"email": "alice@example.com", "email_verified": true}))),
        userinfo: Arc::new(Mutex::new(json!({
            "sub": "alice-subject", "email": "alice@example.com", "email_verified": true
        }))),
        token_override: Arc::new(Mutex::new(None)),
    };
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks))
        .route("/token", post(token))
        .route("/userinfo", get(userinfo))
        .with_state(StateIdp { idp: idp.clone() });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    idp
}

struct Flow {
    state: String,
    cookie: String,
}

async fn start_link(e: &Env, id: &str, idp: &MockIdp) -> Flow {
    let started = call(
        &e.app,
        "POST",
        &format!("/api/auth/oidc/{id}/link"),
        &e.session,
        Some(json!({})),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.json);
    let url = started.json["url"].as_str().unwrap();
    let state = query_param(url, "state").unwrap();
    let nonce = query_param(url, "nonce").unwrap();
    assert!(state.len() > 20);
    assert!(!url.contains("offline_access"), "{url}");
    assert!(url.contains("prompt=select_account"), "{url}");
    idp.set_nonce(&nonce);
    let cookie = header_cookie(&started.headers).expect("flow cookie");
    Flow { state, cookie }
}

async fn callback(e: &Env, id: &str, flow: &Flow, session: &[(&'static str, String)]) -> Answer {
    let headers = with_flow_cookie(session, &flow.cookie);
    call(
        &e.app,
        "GET",
        &format!("/api/auth/oidc/{id}/callback?code=auth-code&state={}", flow.state),
        &headers,
        None,
    )
    .await
}

async fn link_count(e: &Env, id: &str) -> usize {
    crate::db::server::with_server_db(&e.server_db, {
        let id = id.to_string();
        move |c| crate::db::server::list_oidc_links_by_provider(c, &id)
    })
    .await
    .unwrap()
    .len()
}

#[tokio::test]
async fn admin_provider_create_rejects_duplicate_without_overwriting_secret() {
    let e = env().await;
    let first = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.json);
    assert_eq!(first.json["provider"]["hasSecret"], true);

    let duplicate = call(
        &e.app,
        "POST",
        "/api/admin/sso/providers",
        &e.session,
        Some(provider_payload("example", "Changed", "https://idp2.example", "")),
    )
    .await;
    assert_eq!(duplicate.status, StatusCode::CONFLICT, "{}", duplicate.json);

    let list = call(&e.app, "GET", "/api/admin/sso/providers", &e.session, None).await;
    assert_eq!(list.status, StatusCode::OK);
    let providers = list.json["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["displayName"], "Example");
    assert_eq!(providers[0]["issuer"], "https://idp.example");
    assert_eq!(providers[0]["hasSecret"], true, "the existing secret is kept");

    let log = crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_admin_log(c, 10))
        .await
        .unwrap();
    assert_eq!(log[0].action, "add_sso_provider");
    assert_eq!(log[0].target.as_deref(), Some("example"));
}

#[tokio::test]
async fn admin_provider_issuer_change_clears_links_and_delete_removes_provider() {
    let e = env().await;
    let created = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.json);

    let link = crate::db::server::OidcLink {
        provider_id: "example".into(),
        issuer: "https://idp.example".into(),
        subject: "alice-sub".into(),
        user_hash: "alice-hash".into(),
        login: "alice@example.com".into(),
        email: Some("alice@example.com".into()),
        refresh_sealed: None,
        last_login_at: None,
    };
    crate::db::server::with_server_db(&e.server_db, { let link = link.clone(); move |c| crate::db::server::save_oidc_link(c, &link, 1) })
        .await
        .unwrap();

    let updated = call(
        &e.app,
        "PUT",
        "/api/admin/sso/providers/example",
        &e.session,
        Some(provider_payload("example", "Example", "https://idp2.example", "")),
    )
    .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.json);
    assert_eq!(updated.json["provider"]["issuer"], "https://idp2.example");
    assert_eq!(updated.json["provider"]["hasSecret"], true);
    assert!(
        crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_oidc_links_by_provider(c, "example"))
            .await
            .unwrap()
            .is_empty(),
        "links of the old issuer are gone"
    );

    let link = crate::db::server::OidcLink { issuer: "https://idp2.example".into(), ..link };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_link(c, &link, 2))
        .await
        .unwrap();
    let deleted = call(&e.app, "DELETE", "/api/admin/sso/providers/example", &e.session, None).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.json);
    assert_eq!(deleted.json["removed"], true);
    assert!(crate::db::server::with_server_db(&e.server_db, crate::db::server::list_oidc_providers)
        .await
        .unwrap()
        .is_empty());
    assert!(crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_oidc_links_by_provider(c, "example"))
        .await
        .unwrap()
        .is_empty());

    let log = crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_admin_log(c, 10))
        .await
        .unwrap();
    let actions: Vec<&str> = log.iter().map(|e| e.action.as_str()).collect();
    assert_eq!(actions, ["delete_sso_provider", "update_sso_provider", "add_sso_provider"]);
}

#[tokio::test]
async fn non_admin_is_forbidden_from_provider_admin() {
    let e = env_non_admin().await;
    for (method, uri, body) in [
        ("GET", "/api/admin/sso/providers", None),
        ("POST", "/api/admin/sso/providers", Some(provider_payload("example", "Example", "https://idp.example", "secret"))),
        ("PUT", "/api/admin/sso/providers/example", Some(provider_payload("example", "Example", "https://idp.example", "secret"))),
        ("DELETE", "/api/admin/sso/providers/example", None),
    ] {
        let reply = call(&e.app, method, uri, &e.session, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {uri}: {}", reply.json);
        assert_eq!(reply.json["error"]["code"], "NOT_ADMIN", "{method} {uri}: {}", reply.json);
    }
}

#[tokio::test]
async fn admin_and_linking_require_recent_reauthentication() {
    let e = env_no_reauth().await;
    let list = call(&e.app, "GET", "/api/admin/sso/providers", &e.session, None).await;
    assert_eq!(list.status, StatusCode::UNAUTHORIZED);
    assert_eq!(list.json["error"]["code"], "REAUTH_REQUIRED");
    let create = call(
        &e.app,
        "POST",
        "/api/admin/sso/providers",
        &e.session,
        Some(provider_payload("example", "Example", "https://idp.example", "secret")),
    )
    .await;
    assert_eq!(create.status, StatusCode::UNAUTHORIZED);
    assert_eq!(create.json["error"]["code"], "REAUTH_REQUIRED");
    let link = call(&e.app, "POST", "/api/auth/oidc/example/link", &e.session, Some(json!({}))).await;
    assert_eq!(link.status, StatusCode::UNAUTHORIZED);
    assert_eq!(link.json["error"]["code"], "REAUTH_REQUIRED");
    let unlink = call(&e.app, "POST", "/api/auth/oidc/example/unlink", &e.session, Some(json!({}))).await;
    assert_eq!(unlink.status, StatusCode::UNAUTHORIZED);
    assert_eq!(unlink.json["error"]["code"], "REAUTH_REQUIRED");
}

#[tokio::test]
async fn private_provider_needs_oidc_allowed_private_hosts() {
    let e = env().await;
    let refused = create_provider(&e, "example", "https://10.0.0.1").await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.json);
    let refused = create_provider(&e, "loopback", "https://[::1]").await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.json);

    let e = env_with(|c| c.oidc_allowed_private_hosts = "127.0.0.1/32, 10.0.0.0/8".into()).await;
    let allowed = create_provider(&e, "example", "https://10.0.0.1").await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.json);
}

#[tokio::test]
async fn redirect_uri_validation_does_not_require_private_hosts_allowlist() {
    let e = env_with(|c| c.oidc_allowed_private_hosts = String::new()).await;
    let mut payload = provider_payload("example", "Example", "https://idp.example", "secret");
    payload["redirectUri"] = json!("http://192.168.1.10:3000/api/auth/oidc/example/callback");
    let created = call(&e.app, "POST", "/api/admin/sso/providers", &e.session, Some(payload)).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.json);

    for bad in [
        "ftp://mail.example.com/api/auth/oidc/bad/callback",
        "https://user:pass@mail.example.com/api/auth/oidc/bad/callback",
        "https://mail.example.com/api/auth/oidc/bad/callback#fragment",
        "/api/auth/oidc/bad/callback",
    ] {
        let mut payload = provider_payload("bad", "Bad", "https://idp.example", "secret");
        payload["redirectUri"] = json!(bad);
        let refused = call(&e.app, "POST", "/api/admin/sso/providers", &e.session, Some(payload)).await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{bad}: {}", refused.json);
    }
}

#[tokio::test]
async fn successful_link_without_email_verified_and_unlink() {
    let e = env().await;
    let idp = mock_idp().await;
    idp.set_extra(json!({"email": "alice@example.com"})); // no email_verified (Entra ID)
    let created = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.json);

    let flow = start_link(&e, "example", &idp).await;
    let done = callback(&e, "example", &flow, &e.session).await;
    assert_eq!(done.status, StatusCode::SEE_OTHER);
    let location = done.headers.get("location").unwrap().to_str().unwrap();
    assert!(location.contains("sso=connected"), "{location}");
    assert_eq!(link_count(&e, "example").await, 1);

    let status = call(&e.app, "GET", "/api/auth/sso/status", &e.session, None).await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.json["providers"][0]["linked"], true);
    assert_eq!(status.json["providers"][0]["email"], "alice@example.com");

    let unlink = call(&e.app, "POST", "/api/auth/oidc/example/unlink", &e.session, Some(json!({}))).await;
    assert_eq!(unlink.status, StatusCode::OK, "{}", unlink.json);
    assert_eq!(unlink.json["removed"], true);
    assert_eq!(link_count(&e, "example").await, 0);
}

#[tokio::test]
async fn callback_from_provider_redirect_uses_the_live_session() {
    // A cross-site redirect from the provider carries the SameSite=Lax flow
    // cookie but not the SameSite=Strict session cookies.
    let e = env().await;
    let idp = mock_idp().await;
    create_provider(&e, "example", &idp.issuer).await;
    let flow = start_link(&e, "example", &idp).await;
    let done = callback(&e, "example", &flow, &[]).await;
    assert_eq!(done.status, StatusCode::SEE_OTHER);
    assert!(done.headers.get("location").unwrap().to_str().unwrap().contains("sso=connected"));
    assert_eq!(link_count(&e, "example").await, 1);
}

#[tokio::test]
async fn link_falls_back_to_userinfo_without_email_claim() {
    let e = env().await;
    let idp = mock_idp().await;
    idp.set_extra(json!({})); // no email in ID token
    create_provider(&e, "example", &idp.issuer).await;
    let flow = start_link(&e, "example", &idp).await;
    let done = callback(&e, "example", &flow, &e.session).await;
    assert_eq!(done.status, StatusCode::SEE_OTHER);
    assert!(done.headers.get("location").unwrap().to_str().unwrap().contains("sso=connected"));
    let status = call(&e.app, "GET", "/api/auth/sso/status", &e.session, None).await;
    assert_eq!(status.json["providers"][0]["linked"], true);
    assert_eq!(status.json["providers"][0]["email"], "alice@example.com");
}

#[tokio::test]
async fn link_without_provider_email_stores_none() {
    let e = env().await;
    let idp = mock_idp().await;
    idp.set_extra(json!({})); // no email in ID token
    idp.set_userinfo(json!({"sub": "alice-subject"})); // or in userinfo
    create_provider(&e, "example", &idp.issuer).await;
    let flow = start_link(&e, "example", &idp).await;
    let done = callback(&e, "example", &flow, &e.session).await;
    assert_eq!(done.status, StatusCode::SEE_OTHER);
    assert!(done.headers.get("location").unwrap().to_str().unwrap().contains("sso=connected"));
    let status = call(&e.app, "GET", "/api/auth/sso/status", &e.session, None).await;
    assert_eq!(status.json["providers"][0]["linked"], true);
    assert!(status.json["providers"][0]["email"].is_null());
    let link = crate::db::server::with_server_db(&e.server_db, |c| {
        crate::db::server::find_oidc_link_by_user(c, &crate::auth::user_data::hash_email("alice@example.com"), "example")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(link.email.is_none());
}

#[tokio::test]
async fn callback_failure_paths_do_not_link() {
    let e = env().await;
    let idp = mock_idp().await;
    create_provider(&e, "example", &idp.issuer).await;

    // Wrong/tampered state.
    let flow = start_link(&e, "example", &idp).await;
    let bad = Flow { state: format!("{}x", flow.state), cookie: flow.cookie.clone() };
    let reply = callback(&e, "example", &bad, &e.session).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    assert!(reply.headers.get("location").unwrap().to_str().unwrap().contains("sso_login="));
    assert_eq!(link_count(&e, "example").await, 0);

    // Wrong cookie nonce.
    let flow = start_link(&e, "example", &idp).await;
    let bad_cookie = flow.cookie.replacen(&flow.cookie.split('=').nth(1).unwrap().split('.').next().unwrap().to_string(), "wrong-nonce", 1);
    let bad = Flow { state: flow.state.clone(), cookie: bad_cookie };
    let reply = callback(&e, "example", &bad, &e.session).await;
    assert!(reply.headers.get("location").unwrap().to_str().unwrap().contains("sso=link_failed"));
    assert_eq!(link_count(&e, "example").await, 0);

    // Wrong token nonce.
    let flow = start_link(&e, "example", &idp).await;
    idp.set_nonce("wrong-token-nonce");
    let reply = callback(&e, "example", &flow, &e.session).await;
    assert!(reply.headers.get("location").unwrap().to_str().unwrap().contains("sso=link_failed"));
    assert_eq!(link_count(&e, "example").await, 0);


    // Signed in as another user (session does not match the sealed state).
    let (browser, account, token) = setup_test_account(&e.store, "bob@example.com");
    let bob = auth_headers(&browser, &account, &token);
    let flow = start_link(&e, "example", &idp).await;
    let reply = callback(&e, "example", &flow, &bob).await;
    assert!(reply.headers.get("location").unwrap().to_str().unwrap().contains("sso=link_failed"));
    assert_eq!(link_count(&e, "example").await, 0);

    // alg: none and HS256 ID tokens are refused.
    let none_token = "eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.eyJzdWIiOiJhbGljZS1zdWJqZWN0In0.";
    for token in [
        none_token.to_string(),
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &json!({"iss": idp.issuer, "sub": "alice-subject", "aud": "client-id", "exp": crate::auth::oidc::now() + 3600}),
            &jsonwebtoken::EncodingKey::from_secret(b"secret"),
        )
        .unwrap(),
    ] {
        let flow = start_link(&e, "example", &idp).await;
        idp.set_token_override(Some(token));
        let reply = callback(&e, "example", &flow, &e.session).await;
        idp.set_token_override(None);
        assert!(
            reply.headers.get("location").is_some_and(|l| l.to_str().unwrap().contains("sso=link_failed")),
            "status {:?} headers {:?} body {}",
            reply.status,
            reply.headers,
            reply.json
        );
        assert_eq!(link_count(&e, "example").await, 0);
    }

    // No live session (signed out before the callback).
    let flow = start_link(&e, "example", &idp).await;
    e.store.remove_account(&e.account_id);
    let reply = callback(&e, "example", &flow, &[]).await;
    assert!(reply.headers.get("location").unwrap().to_str().unwrap().contains("sso=link_failed"));
    assert_eq!(link_count(&e, "example").await, 0);
}

#[tokio::test]
async fn signin_cookie_uses_host_prefix_and_root_path() {
    let e = env_with(|c| {
        c.base_path = Some("/webmail".into());
        c.cookie_secure = "true".into();
    })
    .await;
    let a = call(
        &e.app,
        "GET",
        "/webmail/api/auth/oidc/example/callback?code=x&state=y",
        &[],
        None,
    )
    .await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    let cookie = a.headers.get("set-cookie").unwrap().to_str().unwrap();
    assert!(cookie.starts_with("__Host-rav_oidc_signin=;"), "{cookie}");
    assert!(cookie.contains("Path=/;"), "{cookie}");
    assert!(cookie.contains(" Secure;"), "{cookie}");
    let location = a.headers.get("location").unwrap().to_str().unwrap();
    assert!(location.starts_with("/webmail/?sso_login=unavailable"), "{location}");
}

async fn seed_session_link(e: &Env, login: &str, provider_id: &str, issuer: &str, subject: &str) {
    let provider = crate::db::server::OidcProviderRecord {
        id: provider_id.into(),
        display_name: "Example".into(),
        issuer: issuer.into(),
        client_id: "client-id".into(),
        client_secret_sealed: crate::auth::oidc::seal_secret("secret"),
        redirect_uri: format!("https://mail.example.com/api/auth/oidc/{provider_id}/callback"),
        scopes: "openid email profile".into(),
        enabled: true,
        trusted_admin_two_step: false,
        created_at: 1,
        updated_at: 1,
    };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &provider))
        .await
        .unwrap();
    let link = crate::db::server::OidcLink {
        provider_id: provider_id.into(),
        issuer: issuer.into(),
        subject: subject.into(),
        user_hash: crate::auth::user_data::hash_email(login),
        login: login.into(),
        email: Some(login.into()),
        refresh_sealed: Some(crate::auth::oidc::seal_refresh("refresh-0").unwrap()),
        last_login_at: None,
    };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_link(c, &link, 1))
        .await
        .unwrap();
}

async fn seed_provider_and_link(e: &Env) -> (String, String) {
    seed_session_link(e, "alice@example.com", "example", "https://idp.example", "alice-sub").await;
    let (account_id, _, marker) = oidc_session(e, "alice@example.com", "example", "https://idp.example", "alice-sub");
    let token = crate::auth::oidc::mint_mailbox_token(
        "alice@example.com",
        &crate::auth::user_data::hash_email("alice@example.com"),
        "example",
        "https://idp.example",
        "alice-sub",
        &crate::auth::oidc::session_marker_ref(&marker),
    )
    .unwrap();
    (token, account_id)
}

fn oidc_session(
    e: &Env,
    login: &str,
    provider_id: &str,
    issuer: &str,
    subject: &str,
) -> (String, Vec<(&'static str, String)>, String) {
    let browser_id = e.store.create_browser();
    let marker = crate::auth::oidc::encode_mail_secret(provider_id, issuer, subject).unwrap();
    let user_hash = crate::auth::user_data::hash_email(login);
    let (token, account_id) = e.store.add_account_to_browser(
        &browser_id,
        login.to_string(),
        marker.clone(),
        user_hash,
        crate::auth::session::ServerEndpoint { host: "imap.example.com".into(), port: 993, tls: true },
        crate::auth::session::ServerEndpoint { host: "smtp.example.com".into(), port: 587, tls: true },
    );
    e.store.set_auth_method(&account_id, crate::auth::session::AuthMethod::Oidc);
    let headers = auth_headers(&browser_id, &account_id, &token);
    (account_id, headers, marker)
}

async fn add_oidc_session(
    e: &Env,
    login: &str,
    provider_id: &str,
    issuer: &str,
    subject: &str,
) -> (String, Vec<(&'static str, String)>) {
    let link_exists = crate::db::server::with_server_db(&e.server_db, {
        let user_hash = crate::auth::user_data::hash_email(login);
        let provider_id = provider_id.to_string();
        move |c| crate::db::server::find_oidc_link_by_user(c, &user_hash, &provider_id)
    })
    .await
    .ok()
    .flatten()
    .is_some();
    if !link_exists {
        seed_session_link(e, login, provider_id, issuer, subject).await;
    }
    let (account_id, headers, _) = oidc_session(e, login, provider_id, issuer, subject);
    (account_id, headers)
}

async fn call_internal(
    app: &Router,
    token: Option<&str>,
    secret: Option<&str>,
) -> (StatusCode, Value) {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    let mut req = Request::builder()
        .method("POST")
        .uri("/internal/sso/introspect")
        .header("content-type", "application/x-www-form-urlencoded");
    if let Some(secret) = secret {
        let cred = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("dovecot:{secret}"),
        );
        req = req.header("authorization", format!("Basic {cred}"));
    }
    let body = token.map(|t| format!("token={t}")).unwrap_or_default();
    let mut req = req.body(Body::from(body)).unwrap();
    req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn public_providers_only_offer_enabled_providers_when_mailbox_sso_is_configured() {
    let e = env().await;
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
    crate::db::server::with_server_db(&e.server_db, {
        let provider = provider.clone();
        move |c| crate::db::server::save_oidc_provider(c, &provider)
    })
    .await
    .unwrap();
    let off = call(&e.app, "GET", "/api/auth/providers", &[], None).await;
    assert_eq!(off.status, StatusCode::OK);
    assert_eq!(off.json["providers"], json!([]), "without the mailbox path SSO sign-in is not offered");

    let e = env_with(|c| {
        c.user_directory_command = None;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
    })
    .await;
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &provider))
        .await
        .unwrap();
    let on = call(&e.app, "GET", "/api/auth/providers", &[], None).await;
    assert_eq!(on.status, StatusCode::OK);
    assert_eq!(on.json["providers"][0]["id"], "example");
    assert_eq!(on.json["providers"][0]["display_name"], "Example");
}

#[tokio::test]
async fn callback_signs_in_a_linked_identity_without_creating_an_account() {
    let issuer = crate::auth::oidc::tests::test_mock_oidc("http://LOCAL".into()).await;
    let e = env_with(|c| {
        c.user_directory_command = None;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
    })
    .await;
    let provider = crate::db::server::OidcProviderRecord {
        id: "example".into(),
        display_name: "Example".into(),
        issuer: issuer.clone(),
        client_id: "client-id".into(),
        client_secret_sealed: crate::auth::oidc::seal_secret("client-secret"),
        redirect_uri: "https://mail.example.com/api/auth/oidc/example/callback".into(),
        scopes: "openid email profile offline_access".into(),
        enabled: true,
        trusted_admin_two_step: false,
        created_at: 1,
        updated_at: 1,
    };
    let link = crate::db::server::OidcLink {
        provider_id: "example".into(),
        issuer: issuer.clone(),
        subject: "alice-subject".into(),
        user_hash: crate::auth::user_data::hash_email("alice@example.com"),
        login: "alice@example.com".into(),
        email: Some("alice@example.com".into()),
        refresh_sealed: Some(crate::auth::oidc::seal_refresh("refresh-0").unwrap()),
        last_login_at: None,
    };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &provider))
        .await
        .unwrap();
    let link_saved = link.clone();
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_link(c, &link_saved, 1))
        .await
        .unwrap();
    let state = crate::auth::oidc::seal_state("nonce-test", "login", "example", "").unwrap();
    let resp = call(
        &e.app,
        "GET",
        &format!("/api/auth/oidc/example/callback?code=code&state={state}"),
        &[("cookie", "rav_oidc_signin=nonce-test.verifier".to_string())],
        None,
    )
    .await;
    assert_eq!(resp.status, StatusCode::SEE_OTHER, "{}", resp.json);
    assert_eq!(resp.headers.get("location").unwrap(), "/mail");
    let cookies = resp
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>();
    assert!(cookies.iter().any(|c| c.starts_with("rav_session_")), "{cookies:?}");
    assert!(cookies.iter().any(|c| c.starts_with("rav_browser=")), "{cookies:?}");
    assert!(cookies.iter().any(|c| c.starts_with("rav_oidc_signin=;") && c.contains("Max-Age=0")), "{cookies:?}");
    let session = e
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header("cookie", cookies.join("; "))
                .header("x-active-account", cookies.iter().find_map(|c| c.strip_prefix("rav_session_").and_then(|c| c.split('=').next())).unwrap_or(""))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session.status(), StatusCode::OK, "the SSO session works");
    let account_id = cookies
        .iter()
        .find_map(|c| c.strip_prefix("rav_session_").and_then(|c| c.split('=').next()))
        .unwrap();
    assert!(
        !e.admin.recently_authenticated(account_id),
        "SSO sign-in does not open the re-authentication window"
    );
    let updated = crate::db::server::with_server_db(&e.server_db, {
        let issuer = issuer.clone();
        move |c| crate::db::server::find_oidc_link_by_subject(c, "example", &issuer, "alice-subject")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(crate::auth::oidc::open_refresh(updated.refresh_sealed.as_deref().unwrap()).as_deref(), Some("refresh-1"));
    assert!(updated.last_login_at.is_some(), "a successful SSO sign-in is recorded on the link");
}

/// A mailbox-SSO environment with the mock provider configured as "example"
/// and its subject ("alice-subject") linked to `login`.
async fn signin_env(login: &'static str) -> (Env, MockIdp) {
    let e = env_with(|c| {
        c.user_directory_command = None;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
    })
    .await;
    let idp = mock_idp().await;
    seed_session_link(&e, login, "example", &idp.issuer, "alice-subject").await;
    (e, idp)
}

/// `GET .../start` with these headers; the provider is told the nonce.
/// Returns the sealed state and the flow cookie.
async fn start_signin(e: &Env, idp: &MockIdp, headers: &[(&'static str, String)]) -> Flow {
    let started = call(&e.app, "GET", "/api/auth/oidc/example/start", headers, None).await;
    assert_eq!(started.status, StatusCode::SEE_OTHER, "{}", started.json);
    let url = started.headers.get("location").unwrap().to_str().unwrap().to_string();
    idp.set_nonce(&query_param(&url, "nonce").unwrap());
    Flow { state: query_param(&url, "state").unwrap(), cookie: header_cookie(&started.headers).expect("flow cookie") }
}

fn set_cookies(headers: &HeaderMap) -> Vec<String> {
    headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok().map(str::to_string)).collect()
}

#[tokio::test]
async fn sso_signin_joins_the_browser_that_started_it() {
    let (e, idp) = signin_env("bob@example.com").await;
    let browser_id = e.t.auth.0.clone();
    // Alice is signed in in this browser; Bob signs in with SSO next to her.
    let flow = start_signin(&e, &idp, &e.session).await;
    // The provider's redirect back is cross-site: no SameSite=Strict cookies.
    let resp = callback(&e, "example", &flow, &[]).await;
    assert_eq!(resp.status, StatusCode::SEE_OTHER, "{}", resp.json);
    assert_eq!(resp.headers.get("location").unwrap(), "/mail");
    let cookies = set_cookies(&resp.headers);
    assert!(cookies.iter().any(|c| c.starts_with(&format!("rav_browser={browser_id};"))), "{cookies:?}");
    let emails: Vec<String> = e.store.get_browser_accounts(&browser_id).into_iter().map(|a| a.email).collect();
    assert!(emails.contains(&"alice@example.com".to_string()) && emails.contains(&"bob@example.com".to_string()), "{emails:?}");
    assert!(e.store.get_session_for_account(&e.account_id).is_some(), "Alice stays signed in");

    // Signing in again with the same account in the same browser adds nothing.
    let flow = start_signin(&e, &idp, &e.session).await;
    let resp = callback(&e, "example", &flow, &[]).await;
    assert_eq!(resp.status, StatusCode::SEE_OTHER);
    assert_eq!(resp.headers.get("location").unwrap(), "/mail");
    assert_eq!(e.store.get_browser_accounts(&browser_id).len(), 2);

    // A browser the store no longer knows (or none) gets a new one.
    let flow = start_signin(&e, &idp, &[("cookie", "rav_browser=unknown-browser".to_string())]).await;
    let resp = callback(&e, "example", &flow, &[]).await;
    assert_eq!(resp.status, StatusCode::SEE_OTHER);
    let cookies = set_cookies(&resp.headers);
    let new_browser = cookies.iter().find_map(|c| c.strip_prefix("rav_browser=")).and_then(|c| c.split(';').next()).unwrap();
    assert!(new_browser != "unknown-browser" && new_browser != browser_id, "{cookies:?}");
}

#[tokio::test]
async fn a_custom_server_session_cannot_link_sso() {
    let e = env().await;
    let idp = mock_idp().await;
    create_provider(&e, "example", &idp.issuer).await;
    let browser_id = e.store.create_browser();
    let (token, account_id) = e.store.add_account_to_browser(
        &browser_id,
        "alice@example.com".into(),
        "password".into(),
        "custom-server-directory".into(),
        crate::auth::session::ServerEndpoint { host: "imap.other.example".into(), port: 993, tls: true },
        crate::auth::session::ServerEndpoint { host: "smtp.other.example".into(), port: 587, tls: true },
    );
    e.admin.stamp(&account_id, std::time::Instant::now());
    let custom = auth_headers(&browser_id, &account_id, &token);
    let started = call(&e.app, "POST", "/api/auth/oidc/example/link", &custom, Some(json!({}))).await;
    assert_eq!(started.status, StatusCode::BAD_REQUEST, "{}", started.json);
    assert!(started.headers.get("set-cookie").is_none());
    assert_eq!(link_count(&e, "example").await, 0);
}

#[tokio::test]
async fn sso_signin_refuses_a_link_to_another_data_directory() {
    let (e, idp) = signin_env("bob@example.com").await;
    // The link names a directory the login does not resolve to (as one made
    // from a custom-server session would).
    crate::db::server::with_server_db(&e.server_db, |c| {
        let mut link = crate::db::server::find_oidc_link_by_user(c, &crate::auth::user_data::hash_email("bob@example.com"), "example")?.unwrap();
        crate::db::server::delete_oidc_link(c, &link.user_hash, "example")?;
        link.user_hash = "custom-server-directory".into();
        crate::db::server::save_oidc_link(c, &link, 2)
    })
    .await
    .unwrap();
    let flow = start_signin(&e, &idp, &[]).await;
    let resp = callback(&e, "example", &flow, &[]).await;
    assert_eq!(resp.status, StatusCode::SEE_OTHER);
    let location = resp.headers.get("location").unwrap().to_str().unwrap();
    assert!(location.contains("sso_login=unlinked"), "{location}");
    assert!(!set_cookies(&resp.headers).iter().any(|c| c.starts_with("rav_session_")), "no session");
    assert!(e.store.get_browser_accounts(&e.t.auth.0).len() == 1);
}

#[tokio::test]
async fn administrators_list_and_remove_a_users_sso_links_and_resets_remove_them() {
    let e = env().await;
    let bob_hash = crate::auth::user_data::hash_email("bob@example.com");
    let bob_link = |e: &Env| {
        let server_db = e.server_db.clone();
        let hash = bob_hash.clone();
        async move {
            crate::db::server::with_server_db(&server_db, move |c| crate::db::server::find_oidc_link_by_user(c, &hash, "example"))
                .await
                .unwrap()
        }
    };
    let (sso_account, _, _) = {
        seed_session_link(&e, "bob@example.com", "example", "https://idp.example", "bob-sub").await;
        oidc_session(&e, "bob@example.com", "example", "https://idp.example", "bob-sub")
    };

    let listed = call(&e.app, "GET", "/api/admin/users/bob@example.com/sso-links", &e.session, None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.json);
    assert_eq!(listed.json["links"], json!([{ "providerId": "example", "displayName": "Example", "email": "bob@example.com" }]));

    // Not on oneself (or another administrator).
    let own = call(&e.app, "DELETE", "/api/admin/users/alice@example.com/sso-links/example", &e.session, None).await;
    assert_eq!(own.status, StatusCode::FORBIDDEN);

    let removed = call(&e.app, "DELETE", "/api/admin/users/bob@example.com/sso-links/example", &e.session, None).await;
    assert_eq!(removed.status, StatusCode::OK, "{}", removed.json);
    assert_eq!(removed.json["removed"], true);
    assert!(bob_link(&e).await.is_none());
    assert!(e.store.get_session_for_account(&sso_account).is_none(), "the link's SSO session is signed out");
    let again = call(&e.app, "DELETE", "/api/admin/users/bob@example.com/sso-links/example", &e.session, None).await;
    assert_eq!(again.json["removed"], false);
    let log = crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_admin_log(c, 10)).await.unwrap();
    assert!(log.iter().any(|l| l.action == "remove_sso_link" && l.target.as_deref() == Some("bob@example.com")
        && l.detail.as_deref() == Some("provider=example")), "logged");

    // Resetting two-step removes the links and their sessions, even when
    // the other sessions are kept.
    seed_session_link(&e, "bob@example.com", "example", "https://idp.example", "bob-sub").await;
    let (sso_account, _, _) = oidc_session(&e, "bob@example.com", "example", "https://idp.example", "bob-sub");
    let (password_session, _) = e.t.add_user("bob@example.com");
    let reset = call(
        &e.app,
        "POST",
        "/api/admin/users/bob@example.com/reset-two-step",
        &e.session,
        Some(json!({ "keepSessions": true })),
    )
    .await;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.json);
    assert_eq!(reset.json["ssoLinks"], 1);
    assert!(bob_link(&e).await.is_none());
    assert!(e.store.get_session_for_account(&sso_account).is_none());
    assert!(e.store.get_session_for_account(&password_session.1).is_some(), "keepSessions keeps the password session");

    // Resetting the password removes them too.
    seed_session_link(&e, "bob@example.com", "example", "https://idp.example", "bob-sub").await;
    let reset = call(&e.app, "POST", "/api/admin/users/bob@example.com/reset-password", &e.session, Some(json!({}))).await;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.json);
    assert!(bob_link(&e).await.is_none(), "a password reset removes the SSO links");
    let log = crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_admin_log(c, 10)).await.unwrap();
    assert!(log.iter().any(|l| l.action == "reset_password" && l.detail.as_deref() == Some("sso_links=1")));
}

#[tokio::test]
async fn internal_introspection_checks_the_secret_token_and_account_state() {
    let e = env_with(|c| {
        c.user_directory_command = None;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
    })
    .await;
    let secret = "ab".repeat(32);
    std::fs::write(std::path::Path::new(&e.t.data).join("sso-introspect.key"), &secret).unwrap();
    let (token, account_id) = seed_provider_and_link(&e).await;
    let router = crate::routes::oidc::internal_router(Arc::new(crate::routes::oidc::InternalSso {
        config: e.config.clone(),
        server_db: e.server_db.clone(),
        db_pool_manager: e.db_pool_manager.clone(),
        store: e.store.clone(),
    }));

    let (status, body) = call_internal(&router, Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["active"], false);

    let (status, body) = call_internal(&router, Some(&token), Some("wrong-secret")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["active"], false);

    let (status, body) = call_internal(&router, Some("not-a-token"), Some(&secret)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], false);

    let (status, body) = call_internal(&router, Some(&token), Some(&secret)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], true);
    assert_eq!(body["username"], "alice@example.com");

    e.db_pool_manager.flags().set_disabled("alice@example.com", true);
    let (status, body) = call_internal(&router, Some(&token), Some(&secret)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], false, "a disabled account gets no mailbox login");
    e.db_pool_manager.flags().set_disabled("alice@example.com", false);
    let (status, body) = call_internal(&router, Some(&token), Some(&secret)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], true);
    e.store.remove_account(&account_id);
    let (status, body) = call_internal(&router, Some(&token), Some(&secret)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], false, "a signed-out session invalidates its mailbox tokens");
}


#[tokio::test]
async fn link_state_failures_return_to_settings_and_provider_is_url_encoded() {
    let e = env().await;
    let state = crate::auth::oidc::seal_state("nonce-link", "link", "example", "").unwrap();
    let link = call(
        &e.app,
        "GET",
        &format!("/api/auth/oidc/example/callback?state={state}"),
        &[],
        None,
    )
    .await;
    assert_eq!(link.status, StatusCode::SEE_OTHER, "{}", link.json);
    assert_eq!(
        link.headers.get("location").unwrap(),
        "/mail?sso=link_failed&provider=example#/settings/security",
        "a link failure with a valid link state goes back to Settings"
    );

    let encoded = call(&e.app, "GET", "/api/auth/oidc/bad%22id/callback", &[], None).await;
    assert_eq!(encoded.status, StatusCode::SEE_OTHER);
    let location = encoded.headers.get("location").unwrap().to_str().unwrap();
    assert!(location.contains("provider=bad%22id"), "{location}");
    assert!(!location.contains("bad\"id"), "{location}");
}

#[tokio::test]
async fn oidc_reauth_starts_a_provider_flow_and_callback_stamps_the_session() {
    let issuer = crate::auth::oidc::tests::test_mock_oidc("http://LOCAL".into()).await;
    let e = env_with(|c| {
        c.user_directory_command = None;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
    })
    .await;
    let provider = crate::db::server::OidcProviderRecord {
        id: "example".into(),
        display_name: "Example".into(),
        issuer: issuer.clone(),
        client_id: "client-id".into(),
        client_secret_sealed: crate::auth::oidc::seal_secret("client-secret"),
        redirect_uri: "https://mail.example.com/api/auth/oidc/example/callback".into(),
        scopes: "openid email profile offline_access".into(),
        enabled: true,
        trusted_admin_two_step: false,
        created_at: 1,
        updated_at: 1,
    };
    let link = crate::db::server::OidcLink {
        provider_id: "example".into(),
        issuer: issuer.clone(),
        subject: "alice-subject".into(),
        user_hash: crate::auth::user_data::hash_email("alice@example.com"),
        login: "alice@example.com".into(),
        email: Some("alice@example.com".into()),
        refresh_sealed: Some(crate::auth::oidc::seal_refresh("refresh-0").unwrap()),
        last_login_at: None,
    };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &provider))
        .await
        .unwrap();
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_link(c, &link, 1))
        .await
        .unwrap();
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        &issuer,
        "alice-subject",
    )
    .await;

    let started = call(
        &e.app,
        "POST",
        "/api/auth/oidc/example/reauth",
        &oidc_session,
        Some(json!({ "return_to": "/mail#/settings/security" })),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.json);
    let url = started.json["url"].as_str().unwrap();
    assert!(url.starts_with(&issuer), "{}", started.json);
    assert!(url.contains("prompt=login") && url.contains("max_age=0"), "{url}");

    let extra = serde_json::to_string(&serde_json::json!({
        "account_id": account_id,
        "user_hash": crate::auth::user_data::hash_email("alice@example.com"),
        "return_to": "/mail#/settings/security",
    }))
    .unwrap();
    let state = crate::auth::oidc::seal_state("nonce-test", "reauth", "example", &extra).unwrap();
    let finished = call(
        &e.app,
        "GET",
        &format!("/api/auth/oidc/example/callback?code=code&state={state}"),
        &[("cookie", "rav_oidc_signin=nonce-test.verifier".to_string())],
        None,
    )
    .await;
    assert_eq!(finished.status, StatusCode::SEE_OTHER, "{}", finished.json);
    assert_eq!(finished.headers.get("location").unwrap(), "/mail#/settings/security");
    assert!(e.admin.recently_authenticated(&account_id), "provider confirmation refreshed the TTL");
}

#[tokio::test]
async fn oidc_admin_session_satisfies_admin_2fa_without_a_local_factor() {
    let e = env_with(|c| {
        c.rave_admin_require_2fa = true;
        c.user_directory_command = Some("true".into());
    })
    .await;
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
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &provider))
        .await
        .unwrap();
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        "https://idp.example",
        "alice-subject",
    )
    .await;
    e.admin.stamp(&account_id, std::time::Instant::now());

    let denied = call(&e.app, "GET", "/api/admin/sso/providers", &oidc_session, None).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.json);
    assert_eq!(denied.json["error"]["code"], "ADMIN_2FA_REQUIRED");

    let mut provider = crate::auth::oidc::provider_from_db(&e.server_db, "example").await.unwrap().unwrap();
    provider.trusted_admin_two_step = true;
    let record = crate::db::server::OidcProviderRecord {
        id: provider.id,
        display_name: provider.display_name,
        issuer: provider.issuer,
        client_id: provider.client_id,
        client_secret_sealed: crate::auth::oidc::seal_secret("secret"),
        redirect_uri: provider.redirect_uri,
        scopes: provider.scopes,
        enabled: provider.enabled,
        trusted_admin_two_step: true,
        created_at: 1,
        updated_at: 2,
    };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &record))
        .await
        .unwrap();
    let allowed = call(&e.app, "GET", "/api/admin/sso/providers", &oidc_session, None).await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.json);
}

#[tokio::test]
async fn oidc_sessions_skip_the_local_password_change_gate_and_refuse_local_mfa_controls() {
    let e = env().await;
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        "https://idp.example",
        "alice-subject",
    )
    .await;
    e.admin.stamp(&account_id, std::time::Instant::now());
    e.db_pool_manager.flags().set_must_change("alice@example.com", true);

    let session = call(&e.app, "GET", "/api/auth/session", &oidc_session, None).await;
    assert_eq!(session.status, StatusCode::OK, "{}", session.json);
    assert_eq!(session.json["user"]["mustChangePassword"], false);
    assert_eq!(session.json["user"]["ssoProvider"], "example");

    let mfa = call(
        &e.app,
        "POST",
        "/api/mfa/passkey/register/complete",
        &oidc_session,
        Some(json!({ "nonce": "x", "credential": {} })),
    )
    .await;
    assert_eq!(mfa.status, StatusCode::FORBIDDEN, "{}", mfa.json);
    assert_eq!(mfa.json["error"]["code"], "SSO_SESSION");
}

#[tokio::test]
async fn link_cookie_is_host_prefixed_in_secure_deployments() {
    let e = env_with(|c| {
        c.cookie_secure = "true".into();
    })
    .await;
    let idp = mock_idp().await;
    create_provider(&e, "example", &idp.issuer).await;
    let started = call(
        &e.app,
        "POST",
        "/api/auth/oidc/example/link",
        &e.session,
        Some(json!({})),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.json);
    let cookie = started.headers.get("set-cookie").unwrap().to_str().unwrap();
    assert!(cookie.starts_with("__Host-rav_oidc_signin="), "{cookie}");
    assert!(cookie.contains("Path=/;"), "{cookie}");
    assert!(cookie.contains(" Secure;"), "{cookie}");
    let url = started.json["url"].as_str().unwrap();
    assert!(url.contains("prompt=select_account"), "{url}");
}

#[tokio::test]
async fn stale_auth_time_does_not_confirm_sso_reauth() {
    let e = env().await;
    let idp = mock_idp().await;
    create_provider(&e, "example", &idp.issuer).await;
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        &idp.issuer,
        "alice-subject",
    )
    .await;
    let started = call(
        &e.app,
        "POST",
        "/api/auth/oidc/example/reauth",
        &oidc_session,
        Some(json!({ "return_to": "/mail#/settings/security" })),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.json);
    let url = started.json["url"].as_str().unwrap();
    assert!(url.contains("prompt=login") && url.contains("max_age=0"), "{url}");
    let state = query_param(url, "state").unwrap();
    let nonce = query_param(url, "nonce").unwrap();
    let flow_cookie = header_cookie(&started.headers).expect("flow cookie");
    idp.set_nonce(&nonce);
    idp.set_extra(json!({
        "email": "alice@example.com",
        "email_verified": true,
        "auth_time": crate::auth::oidc::now() - 3600
    }));
    let headers = with_flow_cookie(&oidc_session, &flow_cookie);
    let finished = call(
        &e.app,
        "GET",
        &format!("/api/auth/oidc/example/callback?code=code&state={state}"),
        &headers,
        None,
    )
    .await;
    assert_eq!(finished.status, StatusCode::SEE_OTHER);
    let location = finished.headers.get("location").unwrap().to_str().unwrap();
    assert!(location.contains("sso=reauth_failed"), "{location}");
    assert!(!e.admin.recently_authenticated(&account_id), "stale auth_time must not stamp reauth");
}

#[tokio::test]
async fn sso_reauth_without_auth_time_accepts_a_token_issued_by_the_flow() {
    let (e, idp) = signin_env("alice@example.com").await;
    let (account_id, oidc_session) = add_oidc_session(&e, "alice@example.com", "example", &idp.issuer, "alice-subject").await;
    let started = call(
        &e.app,
        "POST",
        "/api/auth/oidc/example/reauth",
        &oidc_session,
        Some(json!({ "return_to": "/mail#/settings/security" })),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.json);
    let url = started.json["url"].as_str().unwrap();
    let state = query_param(url, "state").unwrap();
    idp.set_nonce(&query_param(url, "nonce").unwrap());
    // As Google and Entra ID by default: no auth_time, only iat (now).
    idp.set_extra(json!({ "email": "alice@example.com", "email_verified": true }));
    let headers = with_flow_cookie(&oidc_session, &header_cookie(&started.headers).expect("flow cookie"));
    let finished = call(&e.app, "GET", &format!("/api/auth/oidc/example/callback?code=code&state={state}"), &headers, None).await;
    assert_eq!(finished.status, StatusCode::SEE_OTHER);
    assert_eq!(finished.headers.get("location").unwrap(), "/mail#/settings/security");
    assert!(e.admin.recently_authenticated(&account_id), "a fresh token from this flow confirms");
}

#[tokio::test]
async fn unlink_ends_sessions_created_through_that_provider() {
    let e = env().await;
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        "https://idp.example",
        "alice-subject",
    )
    .await;
    e.admin.stamp(&account_id, std::time::Instant::now());
    assert!(e.store.get_session_for_account(&account_id).is_some());
    let unlink = call(
        &e.app,
        "POST",
        "/api/auth/oidc/example/unlink",
        &oidc_session,
        Some(json!({})),
    )
    .await;
    assert_eq!(unlink.status, StatusCode::OK, "{}", unlink.json);
    assert_eq!(unlink.json["removed"], true);
    assert!(e.store.get_session_for_account(&account_id).is_none(), "unlink signs out its SSO sessions");
}

#[tokio::test]
async fn disabling_changing_issuer_or_deleting_a_provider_ends_its_sessions() {
    for action in ["disable", "issuer", "delete"] {
        let e = env().await;
        let created = create_provider(&e, "example", "https://idp.example").await;
        assert_eq!(created.status, StatusCode::OK, "{}", created.json);
        let (account_id, _) = add_oidc_session(
            &e,
            "alice@example.com",
            "example",
            "https://idp.example",
            "alice-subject",
        )
        .await;
        assert!(e.store.get_session_for_account(&account_id).is_some());
        let answer = match action {
            "disable" => {
                let mut payload = provider_payload("example", "Example", "https://idp.example", "");
                payload["enabled"] = json!(false);
                payload["clearSecret"] = json!(false);
                call(&e.app, "PUT", "/api/admin/sso/providers/example", &e.session, Some(payload)).await
            }
            "issuer" => {
                let payload = provider_payload("example", "Example", "https://idp2.example", "");
                call(&e.app, "PUT", "/api/admin/sso/providers/example", &e.session, Some(payload)).await
            }
            _ => call(&e.app, "DELETE", "/api/admin/sso/providers/example", &e.session, None).await,
        };
        assert_eq!(answer.status, StatusCode::OK, "{action}: {}", answer.json);
        assert!(e.store.get_session_for_account(&account_id).is_none(), "{action} ends SSO sessions");
    }
}

#[tokio::test]
async fn oidc_session_without_a_valid_marker_is_dropped() {
    let e = env().await;
    seed_session_link(&e, "alice@example.com", "example", "https://idp.example", "alice-subject").await;
    let browser = e.store.create_browser();
    let user_hash = crate::auth::user_data::hash_email("alice@example.com");
    let (token, account_id) = e.store.add_account_to_browser(
        &browser,
        "alice@example.com".into(),
        "ordinary-password".into(),
        user_hash,
        crate::auth::session::ServerEndpoint { host: "imap.example.com".into(), port: 993, tls: true },
        crate::auth::session::ServerEndpoint { host: "smtp.example.com".into(), port: 587, tls: true },
    );
    e.store.set_auth_method(&account_id, crate::auth::session::AuthMethod::Oidc);
    let headers = auth_headers(&browser, &account_id, &token);
    let session = call(&e.app, "GET", "/api/auth/session", &headers, None).await;
    assert_eq!(session.status, StatusCode::UNAUTHORIZED);
    assert_eq!(session.json["error"]["code"], "ACCOUNT_SESSION_EXPIRED");
    assert!(e.store.get_session_for_account(&account_id).is_none(), "the invalid session was removed");
}

#[tokio::test]
async fn database_error_validating_an_sso_session_returns_503_and_keeps_it() {
    let e = env().await;
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        "https://idp.example",
        "alice-subject",
    )
    .await;
    crate::db::server::with_server_db(&e.server_db, |c| {
        c.execute_batch("DROP TABLE oidc_links").map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    let session = call(&e.app, "GET", "/api/auth/session", &oidc_session, None).await;
    assert_eq!(session.status, StatusCode::SERVICE_UNAVAILABLE, "{}", session.json);
    assert_eq!(session.json["error"]["code"], "SERVICE_UNAVAILABLE");
    assert!(e.store.get_session_for_account(&account_id).is_some(), "a database error must not sign the user out");
}

#[tokio::test]
async fn a_disabled_provider_rejects_its_existing_browser_sessions() {
    let e = env().await;
    let (account_id, oidc_session) = add_oidc_session(
        &e,
        "alice@example.com",
        "example",
        "https://idp.example",
        "alice-subject",
    )
    .await;
    // Simulate a provider disabled outside the admin route while the session lives.
    let provider = crate::auth::oidc::provider_from_db(&e.server_db, "example").await.unwrap().unwrap();
    let record = crate::db::server::OidcProviderRecord {
        id: provider.id,
        display_name: provider.display_name,
        issuer: provider.issuer,
        client_id: provider.client_id,
        client_secret_sealed: crate::auth::oidc::seal_secret("secret"),
        redirect_uri: provider.redirect_uri,
        scopes: provider.scopes,
        enabled: false,
        trusted_admin_two_step: false,
        created_at: 1,
        updated_at: 2,
    };
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::save_oidc_provider(c, &record))
        .await
        .unwrap();
    let session = call(&e.app, "GET", "/api/auth/session", &oidc_session, None).await;
    assert_eq!(session.status, StatusCode::UNAUTHORIZED);
    assert!(e.store.get_session_for_account(&account_id).is_none());
}

// ---- Invitations -----------------------------------------------------------

/// A small persistent user-directory helper for invitation tests: `list`,
/// `add`, `disable`, `enable` and `delete` against `<data>/users.txt`.
fn invitation_dir_config(c: &mut AppConfig) {
    let data = c.data_dir.clone();
    let helper = format!("{data}/user-directory.sh");
    let script = r#"#!/bin/sh
data="__DATA__"
file="$data/users.txt"
touch "$file"
input=$(cat)
op=$(printf '%s' "$input" | sed -n 's/.*"op":"\([^"]*\)".*/\1/p')
user=$(printf '%s' "$input" | sed -n 's/.*"username":"\([^"]*\)".*/\1/p')
case "$op" in
  list)
    printf '{"users":['
    sep=""
    while IFS='|' read -r name disabled; do
      [ -z "$name" ] && continue
      printf '%s{"username":"%s","disabled":%s}' "$sep" "$name" "${disabled:-false}"
      sep=","
    done < "$file"
    printf ']}\n'
    ;;
  add)
    if grep -qx "$user|true" "$file" || grep -qx "$user|false" "$file"; then exit 4; fi
    printf '%s|false\n' "$user" >> "$file"
    ;;
  disable)
    tmp="$file.tmp"
    : > "$tmp"
    while IFS='|' read -r name disabled; do
      [ -z "$name" ] && continue
      if [ "$name" = "$user" ]; then
        printf '%s|true\n' "$name" >> "$tmp"
      else
        printf '%s|%s\n' "$name" "${disabled:-false}" >> "$tmp"
      fi
    done < "$file"
    mv "$tmp" "$file"
    ;;
  enable)
    tmp="$file.tmp"
    : > "$tmp"
    while IFS='|' read -r name disabled; do
      [ -z "$name" ] && continue
      if [ "$name" = "$user" ]; then
        printf '%s|false\n' "$name" >> "$tmp"
      else
        printf '%s|%s\n' "$name" "${disabled:-false}" >> "$tmp"
      fi
    done < "$file"
    mv "$tmp" "$file"
    ;;
  delete)
    tmp="$file.tmp"
    grep -v "^$user|" "$file" > "$tmp" || true
    mv "$tmp" "$file"
    ;;
  set_password) ;;
esac
exit 0
"#
    .replace("__DATA__", &data);
    std::fs::write(&helper, script).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    c.user_directory_command = Some(helper);
    c.webauthn_rp_origin = Some("https://mail.example.com".into());
    c.sso_introspect_bind = Some("127.0.0.1:0".into());
    c.sso_introspect_secret_file = Some(format!("{data}/sso-introspect.key"));
}

fn seed_directory_users(e: &Env, users: &[(&str, bool)]) {
    let mut out = String::new();
    for (login, disabled) in users {
        out.push_str(&format!("{login}|{disabled}\n"));
    }
    std::fs::write(std::path::Path::new(&e.t.data).join("users.txt"), out).unwrap();
}

fn invitation_token(url: &str) -> String {
    query_param(url, "token").expect("invite URL has a token")
}

async fn start_invitation_with_query(e: &Env, token: &str, query: &str, idp: &MockIdp) -> Flow {
    let started = call(
        &e.app,
        "GET",
        &format!("/api/auth/invitations/{token}/start{query}"),
        &[],
        None,
    )
    .await;
    assert_eq!(started.status, StatusCode::SEE_OTHER, "{}", started.json);
    let url = started.headers.get("location").unwrap().to_str().unwrap().to_string();
    let state = query_param(&url, "state").expect("state in authorization URL");
    let nonce = query_param(&url, "nonce").expect("nonce in authorization URL");
    assert!(url.starts_with(&idp.issuer), "{url}");
    assert!(url.contains("login_hint="), "{url}");
    idp.set_nonce(&nonce);
    let cookie = header_cookie(&started.headers).expect("flow cookie");
    Flow { state, cookie }
}

async fn start_invitation(e: &Env, token: &str, idp: &MockIdp) -> Flow {
    start_invitation_with_query(e, token, "?provider=example", idp).await
}

fn location_query_param(location: &str, name: &str) -> Option<String> {
    query_param(&format!("https://mail.example.com{location}"), name)
}

fn start_invitation_error_location(location: &str) -> Option<String> {
    location_query_param(location, "error")
}

async fn assert_no_invitation_link(e: &Env, issuer: &str) {
    let issuer = issuer.to_string();
    let link = crate::db::server::with_server_db(&e.server_db, move |c| {
        crate::db::server::find_oidc_link_by_subject(c, "example", &issuer, "new-subject")
    })
    .await
    .unwrap();
    assert!(link.is_none(), "an invitation failure must not create a link");
}

#[tokio::test]
async fn invitations_are_created_resent_revoked_and_only_the_hash_is_stored() {
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "New@Example.com" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    assert_eq!(created.json["sent"], false, "no SMTP server is configured in the test");
    let url = created.json["inviteUrl"].as_str().unwrap();
    assert!(url.starts_with("https://mail.example.com/onboarding?token="), "{url}");
    let token = invitation_token(url);
    let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
    let created_at = created.json["invitation"]["createdAt"].as_i64().unwrap();
    let expires_at = created.json["invitation"]["expiresAt"].as_i64().unwrap();
    assert_eq!(expires_at - created_at, 7 * 24 * 3600, "invitations last 7 days");
    assert_eq!(created.json["invitation"]["login"], "new@example.com");
    let directory = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap();
    assert_eq!(directory.trim(), "new@example.com|false", "a new user was added to the directory");

    let stored = crate::db::server::with_server_db(&e.server_db, {
        let id = id.clone();
        move |c| crate::db::server::find_sso_invitation_by_id(c, &id)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stored.token_sha256.len(), 64);
    assert_ne!(stored.token_sha256, token, "only the token hash is stored");
    assert!(!stored.token_sha256.contains(&token));

    let status = call(&e.app, "GET", &format!("/api/auth/invitations/{token}"), &[], None).await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!((status.json["valid"].as_bool(), status.json["login"].as_str()), (Some(true), Some("new@example.com")));
    assert_eq!(status.headers.get("cache-control").unwrap(), "no-store");
    assert_eq!(status.headers.get("referrer-policy").unwrap(), "no-referrer");

    let listed = call(&e.app, "GET", "/api/admin/invitations", &e.session, None).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.json);
    assert_eq!(listed.json["invitations"].as_array().unwrap().len(), 1);
    assert_eq!(listed.json["invitations"][0]["expired"], false);

    let resent = call(
        &e.app,
        "POST",
        &format!("/api/admin/invitations/{id}/resend"),
        &e.session,
        Some(json!({})),
    )
    .await;
    assert_eq!(resent.status, StatusCode::OK, "{}", resent.json);
    assert_eq!(resent.json["sent"], false);
    let new_url = resent.json["inviteUrl"].as_str().unwrap();
    let new_token = invitation_token(new_url);
    assert_ne!(new_token, token, "resending rotates the token");
    let resent_at = resent.json["invitation"]["lastSentAt"].as_i64().unwrap();
    let resent_expires = resent.json["invitation"]["expiresAt"].as_i64().unwrap();
    assert_eq!(resent_expires - resent_at, 7 * 24 * 3600);
    let old = call(&e.app, "GET", &format!("/api/auth/invitations/{token}"), &[], None).await;
    assert_eq!(old.json["valid"], false);
    assert!(old.json["login"].is_null(), "a rotated link does not reveal the login: {}", old.json);
    let current = call(&e.app, "GET", &format!("/api/auth/invitations/{new_token}"), &[], None).await;
    assert_eq!(current.json["valid"], true, "{}", current.json);
    assert_eq!(current.json["login"], "new@example.com");
    assert_eq!(current.json["provider"]["id"], "example");
    let users = call(&e.app, "GET", "/api/admin/users", &e.session, None).await;
    let invited = users.json["users"].as_array().unwrap().iter().find(|u| u["login"] == "new@example.com").unwrap();
    assert_eq!(invited["invitePending"], true, "{}", invited);
    assert_eq!(users.json["inviteProviders"][0]["id"], "example");

    let revoked = call(&e.app, "DELETE", &format!("/api/admin/invitations/{id}"), &e.session, None).await;
    assert_eq!((revoked.status, revoked.json["removed"].as_bool()), (StatusCode::OK, Some(true)));
    let after = call(&e.app, "GET", &format!("/api/auth/invitations/{new_token}"), &[], None).await;
    assert_eq!((after.json["valid"].as_bool(), after.json["reason"].as_str()), (Some(false), Some("revoked")));
    assert!(after.json["login"].is_null(), "a revoked link does not reveal the login: {}", after.json);
    let users = call(&e.app, "GET", "/api/admin/users", &e.session, None).await;
    let invited = users.json["users"].as_array().unwrap().iter().find(|u| u["login"] == "new@example.com").unwrap();
    assert_eq!(invited["invitePending"], false, "{}", invited);

    let log = call(&e.app, "GET", "/api/admin/log?limit=20", &e.session, None).await;
    let actions: Vec<&str> = log.json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["action"].as_str())
        .collect();
    for expected in ["invite_user", "resend_invitation", "revoke_invitation"] {
        assert!(actions.contains(&expected), "{expected} missing from {actions:?}");
    }
}

#[tokio::test]
async fn invitation_rejects_missing_public_url_disabled_users_and_bad_logins() {
    let e = env().await;
    let missing = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com" })),
    )
    .await;
    assert_eq!(
        (missing.status, missing.json["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("SSO_PRECONDITION")),
        "{}",
        missing.json
    );

    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let protected = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "alice@example.com" })),
    )
    .await;
    assert_eq!(
        (protected.status, protected.json["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("ADMIN_PROTECTED")),
        "{}",
        protected.json
    );
    seed_directory_users(&e, &[("existing@example.com", true)]);
    let disabled = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "existing@example.com" })),
    )
    .await;
    assert_eq!(
        (disabled.status, disabled.json["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("ACCOUNT_DISABLED")),
        "{}",
        disabled.json
    );
    let not_email = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "not-an-address" })),
    )
    .await;
    assert_eq!(
        (not_email.status, not_email.json["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("INVALID_LOGIN")),
        "{}",
        not_email.json
    );
}

#[tokio::test]
async fn invitation_without_an_enabled_provider_does_not_create_a_user() {
    let e = env_with(invitation_dir_config).await;
    let answer = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com" })),
    )
    .await;
    assert_eq!(
        (answer.status, answer.json["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("SSO_PRECONDITION")),
        "{}",
        answer.json
    );
    let users = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap_or_default();
    assert!(!users.contains("new@example.com"), "no directory user was created: {users}");
}

#[tokio::test]
async fn invitation_email_is_sent_when_smtp_is_configured() {
    let e = env_with(|c| {
        invitation_dir_config(c);
        c.smtp_host = Some("smtp.example.com".into());
    })
    .await;
    let provider = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    assert_eq!(created.json["sent"], true, "{}", created.json);
    assert_eq!(e.smtp.sent_count(), 1);
    let message = e.smtp.last_sent().unwrap();
    assert_eq!(message.from, "alice@example.com");
    assert_eq!(message.to, vec!["new@example.com"]);
    assert!(message.text_body.contains(created.json["inviteUrl"].as_str().unwrap()), "{}", message.text_body);
}

#[tokio::test]
async fn an_invitation_links_only_the_verified_matching_email_and_signs_the_user_in() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());

    // The provider's email must match the invitation, not another address.
    idp.set_extra(json!({ "sub": "new-subject", "email": "other@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "error").as_deref(), Some("email_mismatch"), "{location}");
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "token").as_deref(), Some(token.as_str()), "{location}");
    assert!(
        !answer.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).any(|c| c.starts_with("rav_session_")),
        "a mismatch does not sign the user in"
    );
    assert_no_invitation_link(&e, &idp.issuer).await;

    // The email must also be verified by the provider.
    idp.set_extra(json!({ "sub": "new-subject", "email": "new@example.com", "email_verified": false }));
    let flow = start_invitation(&e, &token, &idp).await;
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "error").as_deref(), Some("email_unverified"), "{location}");
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "token").as_deref(), Some(token.as_str()), "{location}");
    assert_no_invitation_link(&e, &idp.issuer).await;

    // The earlier failures did not consume the invitation: a verified match succeeds.
    idp.set_extra(json!({ "sub": "new-subject", "email": "new@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers.get("location").unwrap(), "/mail");
    let cookies: Vec<String> = answer
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    assert!(cookies.iter().any(|c| c.starts_with("rav_session_")), "{cookies:?}");
    assert!(cookies.iter().any(|c| c.starts_with("rav_browser=")), "{cookies:?}");

    let account_id = cookies
        .iter()
        .find_map(|c| c.strip_prefix("rav_session_").and_then(|c| c.split('=').next()))
        .unwrap()
        .to_string();
    let session = call(
        &e.app,
        "GET",
        "/api/auth/session",
        &[("cookie", cookies.join("; ")), ("x-active-account", account_id.clone())],
        None,
    )
    .await;
    assert_eq!(session.status, StatusCode::OK, "{}", session.json);
    assert_eq!(session.json["user"]["email"], "new@example.com");
    assert_eq!(session.json["user"]["ssoProvider"], "example");
    assert_eq!(
        e.store.auth_method_of(&account_id),
        Some(crate::auth::session::AuthMethod::Oidc),
        "the onboarding session is an SSO session"
    );

    let link = crate::db::server::with_server_db(&e.server_db, {
        let issuer = idp.issuer.clone();
        move |c| crate::db::server::find_oidc_link_by_subject(c, "example", &issuer, "new-subject")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(link.login, "new@example.com");
    assert_eq!(link.email.as_deref(), Some("new@example.com"));
    assert_eq!(
        crate::auth::oidc::open_refresh(link.refresh_sealed.as_deref().unwrap()).as_deref(),
        Some("refresh-1")
    );
    assert!(link.last_login_at.is_some(), "accepting an invitation signs the user in through SSO");

    let used = call(&e.app, "GET", &format!("/api/auth/invitations/{token}"), &[], None).await;
    assert_eq!((used.json["valid"].as_bool(), used.json["reason"].as_str()), (Some(false), Some("used")));
    assert!(used.json["login"].is_null(), "a used link does not reveal the login: {}", used.json);
    let listed = call(&e.app, "GET", "/api/admin/invitations", &e.session, None).await;
    assert!(listed.json["invitations"].as_array().unwrap().is_empty());
    let log = call(&e.app, "GET", "/api/admin/log?limit=20", &e.session, None).await;
    let accepted_entry = log.json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["action"] == "accept_invitation")
        .unwrap_or_else(|| panic!("accept_invitation missing from {}", log.json));
    assert_eq!(accepted_entry["target"], "new@example.com");
    let detail = accepted_entry["detail"].as_str().unwrap();
    assert!(detail.contains("provider=example"), "{detail}");
    assert!(detail.contains("subject=new-subject"), "{detail}");
    let again = call(&e.app, "GET", &format!("/api/auth/invitations/{token}/start?provider=example"), &[], None).await;
    assert_eq!(again.status, StatusCode::SEE_OTHER);
    assert_eq!(again.headers.get("location").unwrap(), "/onboarding?error=used");
}

#[tokio::test]
async fn an_invitation_links_a_directory_user_that_never_signed_in() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    seed_directory_users(&e, &[("Existing@Example.com", false)]);

    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "existing@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    assert_eq!(created.json["invitation"]["createdUser"], false);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    idp.set_extra(json!({ "sub": "existing-subject", "email": "existing@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers.get("location").unwrap(), "/mail");

    let link = crate::db::server::with_server_db(&e.server_db, {
        let issuer = idp.issuer.clone();
        move |c| crate::db::server::find_oidc_link_by_subject(c, "example", &issuer, "existing-subject")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(link.login.to_lowercase(), "existing@example.com");
    assert_eq!(link.user_hash, crate::auth::user_data::hash_email("existing@example.com"));
}

#[tokio::test]
async fn an_invitation_rejects_an_account_that_has_signed_in() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    seed_directory_users(&e, &[("Existing@Example.com", false), ("signed@example.com", false)]);
    let hash = crate::auth::user_data::hash_email("Existing@Example.com");
    provision_user_db(std::path::Path::new(&e.t.data).to_str().unwrap(), &hash);
    let signed_hash = e.config.user_hash("signed@example.com");
    crate::db::server::with_server_db(&e.server_db, move |c| {
        crate::db::server::record_login(c, "signed@example.com", &signed_hash, 123)
    })
    .await
    .unwrap();

    for login in ["existing@example.com", "signed@example.com"] {
        let rejected = call(
            &e.app,
            "POST",
            "/api/admin/invitations",
            &e.session,
            Some(json!({ "login": login, "providerId": "example" })),
        )
        .await;
        assert_eq!(
            (rejected.status, rejected.json["error"]["code"].as_str()),
            (StatusCode::CONFLICT, Some("INVITATION_EXISTING_ACCOUNT")),
            "{login}: {}",
            rejected.json
        );
    }
    let listed = call(&e.app, "GET", "/api/admin/invitations", &e.session, None).await;
    assert!(listed.json["invitations"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn an_invitation_cannot_be_used_after_the_account_signed_in_meanwhile() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    seed_directory_users(&e, &[("bob@example.com", false)]);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "bob@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
    idp.set_extra(json!({ "sub": "new-subject", "email": "bob@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;

    // Bob signs in with his password while the invitation is pending.
    let hash = e.config.user_hash("bob@example.com");
    crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::record_login(c, "bob@example.com", &hash, 123))
        .await
        .unwrap();

    // Resending is refused.
    let resent = call(&e.app, "POST", &format!("/api/admin/invitations/{id}/resend"), &e.session, Some(json!({}))).await;
    assert_eq!(
        (resent.status, resent.json["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("INVITATION_EXISTING_ACCOUNT")),
        "{}",
        resent.json
    );
    // Starting the flow again does not send the user to the provider.
    let started = call(&e.app, "GET", &format!("/api/auth/invitations/{token}/start?provider=example"), &[], None).await;
    assert_eq!(started.status, StatusCode::SEE_OTHER);
    let location = started.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(start_invitation_error_location(location).as_deref(), Some("account_used"), "{location}");
    // A flow started before the sign-in does not link the account.
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(start_invitation_error_location(location).as_deref(), Some("account_used"), "{location}");
    assert!(!answer.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).any(|c| c.starts_with("rav_session_")));
    assert_no_invitation_link(&e, &idp.issuer).await;
}

#[tokio::test]
async fn an_invitation_is_pinned_to_its_provider() {
    let first_idp = mock_idp().await;
    let second_idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    seed_directory_users(
        &e,
        &[("pinned@example.com", false), ("pinned2@example.com", false), ("pinned3@example.com", false)],
    );
    let first = create_provider(&e, "example", &first_idp.issuer).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.json);
    let second = call(
        &e.app,
        "POST",
        "/api/admin/sso/providers",
        &e.session,
        Some(provider_payload("other", "Other", &second_idp.issuer, "secret")),
    )
    .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.json);

    // With two providers the administrator must choose one.
    let no_choice = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "pinned@example.com" })),
    )
    .await;
    assert_eq!(
        (no_choice.status, no_choice.json["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("SSO_PRECONDITION")),
        "{}",
        no_choice.json
    );
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "pinned@example.com", "providerId": "other" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    assert_eq!(created.json["invitation"]["providerId"], "other");
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    second_idp.set_extra(json!({ "sub": "pinned-subject", "email": "pinned@example.com", "email_verified": true }));

    // A different ?provider= is refused, and the invitation still works without one.
    let wrong = call(
        &e.app,
        "GET",
        &format!("/api/auth/invitations/{token}/start?provider=example"),
        &[],
        None,
    )
    .await;
    assert_eq!(wrong.status, StatusCode::SEE_OTHER);
    let location = wrong.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(start_invitation_error_location(location).as_deref(), Some("provider"), "{location}");
    assert_eq!(location_query_param(location, "token").as_deref(), Some(token.as_str()), "{location}");

    let flow = start_invitation_with_query(&e, &token, "", &second_idp).await;
    let answer = callback(&e, "other", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers.get("location").unwrap(), "/mail", "{}", answer.json);
    let link = crate::db::server::with_server_db(&e.server_db, {
        let issuer = second_idp.issuer.clone();
        move |c| crate::db::server::find_oidc_link_by_subject(c, "other", &issuer, "pinned-subject")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(link.login, "pinned@example.com");

    // A matching ?provider= also works; a callback cannot use another provider.
    let second_created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "pinned2@example.com", "providerId": "other" })),
    )
    .await;
    assert_eq!(second_created.status, StatusCode::CREATED, "{}", second_created.json);
    let second_token = invitation_token(second_created.json["inviteUrl"].as_str().unwrap());
    second_idp.set_extra(json!({ "sub": "pinned2-subject", "email": "pinned2@example.com", "email_verified": true }));
    let matching = start_invitation_with_query(&e, &second_token, "?provider=other", &second_idp).await;
    let answer = callback(&e, "other", &matching, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers.get("location").unwrap(), "/mail");

    let third_created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "pinned3@example.com", "providerId": "other" })),
    )
    .await;
    assert_eq!(third_created.status, StatusCode::CREATED, "{}", third_created.json);
    let third_token = invitation_token(third_created.json["inviteUrl"].as_str().unwrap());
    let third_id = third_created.json["invitation"]["id"].as_str().unwrap().to_string();
    second_idp.set_extra(json!({ "sub": "pinned3-subject", "email": "pinned3@example.com", "email_verified": true }));
    let other_flow = start_invitation_with_query(&e, &third_token, "?provider=other", &second_idp).await;
    // Even if the stored invitation's provider changes after the flow started,
    // the callback refuses the mismatch and does not consume it.
    crate::db::server::with_server_db(&e.server_db, move |c| {
        c.execute("UPDATE sso_invitations SET provider_id = 'example' WHERE id = ?1", [third_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .unwrap();
    let forged = callback(&e, "other", &other_flow, &[]).await;
    assert_eq!(forged.status, StatusCode::SEE_OTHER);
    let location = forged.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(start_invitation_error_location(location).as_deref(), Some("provider"), "{location}");
    assert_eq!(location_query_param(location, "token").as_deref(), Some(third_token.as_str()), "{location}");
    assert!(!forged.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).any(|c| c.starts_with("rav_session_")));
    let link = crate::db::server::with_server_db(&e.server_db, {
        let issuer = second_idp.issuer.clone();
        move |c| crate::db::server::find_oidc_link_by_subject(c, "other", &issuer, "pinned3-subject")
    })
    .await
    .unwrap();
    assert!(link.is_none());
}

#[tokio::test]
async fn an_invitation_rejects_an_identity_already_linked_to_another_account() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let existing = crate::db::server::OidcLink {
        provider_id: "example".into(),
        issuer: idp.issuer.clone(),
        subject: "shared-subject".into(),
        user_hash: "other-account-hash".into(),
        login: "other@example.com".into(),
        email: Some("other@example.com".into()),
        refresh_sealed: None,
        last_login_at: None,
    };
    crate::db::server::with_server_db(&e.server_db, { let link = existing.clone(); move |c| crate::db::server::save_oidc_link(c, &link, 10) })
        .await
        .unwrap();
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    idp.set_extra(json!({ "sub": "shared-subject", "email": "new@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(start_invitation_error_location(location).as_deref(), Some("linked_elsewhere"), "{location}");
    assert!(!answer.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).any(|c| c.starts_with("rav_session_")));
    let links = crate::db::server::with_server_db(&e.server_db, |c| crate::db::server::list_oidc_links_by_provider(c, "example"))
        .await
        .unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].login, "other@example.com");
    let status = call(&e.app, "GET", &format!("/api/auth/invitations/{token}"), &[], None).await;
    assert_eq!(status.json["valid"], true, "a refused identity does not consume the invitation: {}", status.json);
}

#[tokio::test]
async fn an_expired_invitation_cannot_be_accepted_at_the_callback() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
    idp.set_extra(json!({ "sub": "new-subject", "email": "new@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;
    crate::db::server::with_server_db(&e.server_db, move |c| {
        c.execute("UPDATE sso_invitations SET expires_at = 1 WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .unwrap();
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(start_invitation_error_location(location).as_deref(), Some("expired"), "{location}");
    assert_eq!(location_query_param(location, "token").as_deref(), Some(token.as_str()), "{location}");
    assert!(!answer.headers.get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).any(|c| c.starts_with("rav_session_")));
    assert_no_invitation_link(&e, &idp.issuer).await;
    let status = call(&e.app, "GET", &format!("/api/auth/invitations/{token}"), &[], None).await;
    assert_eq!((status.json["valid"].as_bool(), status.json["reason"].as_str()), (Some(false), Some("expired")));
    assert!(status.json["login"].is_null(), "an expired link does not reveal the login: {}", status.json);
}

#[tokio::test]
async fn revoking_an_invitation_can_remove_the_user_it_created() {
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    assert_eq!(created.json["invitation"]["createdUser"], true);
    let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
    let before = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap();
    assert!(before.contains("new@example.com"), "{before}");
    let revoked = call(
        &e.app,
        "DELETE",
        &format!("/api/admin/invitations/{id}?removeUser=true"),
        &e.session,
        None,
    )
    .await;
    assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.json);
    assert_eq!(revoked.json["removed"], true);
    assert_eq!(revoked.json["userRemoved"], true, "{}", revoked.json);
    let after = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap();
    assert!(!after.contains("new@example.com"), "the created directory user was removed: {after}");

    // An invitation for an existing user never removes that account.
    seed_directory_users(&e, &[("existing@example.com", false)]);
    let existing = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "existing@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(existing.status, StatusCode::CREATED, "{}", existing.json);
    assert_eq!(existing.json["invitation"]["createdUser"], false);
    let existing_id = existing.json["invitation"]["id"].as_str().unwrap().to_string();
    let revoked = call(
        &e.app,
        "DELETE",
        &format!("/api/admin/invitations/{existing_id}?removeUser=true"),
        &e.session,
        None,
    )
    .await;
    assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.json);
    assert_eq!(revoked.json["removed"], true);
    assert_eq!(revoked.json["userRemoved"], false);
    let after = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap();
    assert!(after.contains("existing@example.com"), "{after}");
}

#[tokio::test]
async fn revoking_keeps_an_invite_created_user_who_has_signed_in() {
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    for (login, how) in [("bob@example.com", "signed in"), ("carol@example.com", "has data")] {
        let created = call(
            &e.app,
            "POST",
            "/api/admin/invitations",
            &e.session,
            Some(json!({ "login": login, "providerId": "example" })),
        )
        .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
        assert_eq!(created.json["invitation"]["createdUser"], true);
        let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
        // An administrator reset the password and the user signed in (or
        // has a data directory) before the invitation was revoked.
        let hash = e.config.user_hash(login);
        if how == "signed in" {
            let l = login.to_string();
            crate::db::server::with_server_db(&e.server_db, move |c| crate::db::server::record_login(c, &l, &hash, 123))
                .await
                .unwrap();
        } else {
            provision_user_db(std::path::Path::new(&e.t.data).to_str().unwrap(), &hash);
        }
        let revoked = call(
            &e.app,
            "DELETE",
            &format!("/api/admin/invitations/{id}?removeUser=true"),
            &e.session,
            None,
        )
        .await;
        assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.json);
        assert_eq!(
            (revoked.json["removed"].as_bool(), revoked.json["userRemoved"].as_bool(), revoked.json["userKept"].as_str()),
            (Some(true), Some(false), Some("used")),
            "{how}: {}",
            revoked.json
        );
        let after = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap();
        assert!(after.contains(login), "{how}: the used account stays in the directory: {after}");
        let listed = call(&e.app, "GET", "/api/admin/invitations", &e.session, None).await;
        assert!(listed.json["invitations"].as_array().unwrap().is_empty(), "the invitation itself is revoked");
    }
}

#[tokio::test]
async fn invitation_actions_are_hidden_when_only_a_provider_without_verified_email_is_enabled() {
    let e = env_with(invitation_dir_config).await;
    let microsoft = create_provider(&e, "microsoft", "https://login.microsoftonline.com/common/v2.0").await;
    assert_eq!(microsoft.status, StatusCode::OK, "{}", microsoft.json);
    let users = call(&e.app, "GET", "/api/admin/users", &e.session, None).await;
    assert_eq!(users.status, StatusCode::OK, "{}", users.json);
    assert_eq!(users.json["inviteAvailable"], false, "{}", users.json);
    assert!(users.json["inviteProviders"].as_array().unwrap().is_empty(), "{}", users.json);
    let refused = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com" })),
    )
    .await;
    assert_eq!(
        (refused.status, refused.json["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("SSO_PRECONDITION")),
        "{}",
        refused.json
    );
    let directory = std::fs::read_to_string(std::path::Path::new(&e.t.data).join("users.txt")).unwrap_or_default();
    assert!(!directory.contains("new@example.com"), "{directory}");

    let example = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(example.status, StatusCode::OK, "{}", example.json);
    let users = call(&e.app, "GET", "/api/admin/users", &e.session, None).await;
    assert_eq!(users.json["inviteAvailable"], true, "{}", users.json);
    let ids: Vec<&str> = users.json["inviteProviders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["example"], "{}", users.json);
}

#[tokio::test]
async fn an_in_flight_invitation_flow_is_invalidated_by_resend_and_revoke_and_disabling_the_user() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com" })),
    )
    .await;
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
    idp.set_extra(json!({ "sub": "new-subject", "email": "new@example.com", "email_verified": true }));

    // Resending invalidates a flow started with the old link.
    let old_flow = start_invitation(&e, &token, &idp).await;
    let resent = call(
        &e.app,
        "POST",
        &format!("/api/admin/invitations/{id}/resend"),
        &e.session,
        Some(json!({})),
    )
    .await;
    let new_token = invitation_token(resent.json["inviteUrl"].as_str().unwrap());
    let answer = callback(&e, "example", &old_flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "error").as_deref(), Some("invalid"), "{location}");
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "token").as_deref(), Some(token.as_str()), "{location}");

    // Revoking rejects a flow started before the revocation.
    let flow = start_invitation(&e, &new_token, &idp).await;
    let revoked = call(&e.app, "DELETE", &format!("/api/admin/invitations/{id}"), &e.session, None).await;
    assert_eq!(revoked.status, StatusCode::OK);
    let answer = callback(&e, "example", &flow, &[]).await;
    let location = answer.headers.get("location").unwrap().to_str().unwrap();
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "error").as_deref(), Some("revoked"), "{location}");
    assert_eq!(query_param(&format!("https://mail.example.com{location}"), "token").as_deref(), Some(new_token.as_str()), "{location}");

    // Disabling an existing user revokes their pending invitation too.
    seed_directory_users(&e, &[("existing@example.com", false)]);
    let existing = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "existing@example.com" })),
    )
    .await;
    assert_eq!(existing.status, StatusCode::CREATED, "{}", existing.json);
    let disabled = call(
        &e.app,
        "POST",
        "/api/admin/users/existing%40example.com/disable",
        &e.session,
        Some(json!({})),
    )
    .await;
    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.json);
    let listed = call(&e.app, "GET", "/api/admin/invitations", &e.session, None).await;
    assert!(listed.json["invitations"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn an_invitation_joins_the_browser_that_started_it() {
    let idp = mock_idp().await;
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    idp.set_extra(json!({ "sub": "browser-subject", "email": "new@example.com", "email_verified": true }));
    let started = call(
        &e.app,
        "GET",
        &format!("/api/auth/invitations/{token}/start?provider=example"),
        &e.session,
        None,
    )
    .await;
    assert_eq!(started.status, StatusCode::SEE_OTHER, "{}", started.json);
    let url = started.headers.get("location").unwrap().to_str().unwrap().to_string();
    let nonce = query_param(&url, "nonce").unwrap();
    idp.set_nonce(&nonce);
    let flow = Flow { state: query_param(&url, "state").unwrap(), cookie: header_cookie(&started.headers).unwrap() };
    let browser_id = e.t.auth.0.clone();

    // The provider's redirect back is cross-site: no SameSite=Strict cookies.
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.json);
    assert_eq!(answer.headers.get("location").unwrap(), "/mail");
    let cookies = set_cookies(&answer.headers);
    assert!(cookies.iter().any(|c| c.starts_with(&format!("rav_browser={browser_id};"))), "{cookies:?}");
    let emails: Vec<String> = e.store.get_browser_accounts(&browser_id).into_iter().map(|a| a.email).collect();
    assert!(
        emails.contains(&"alice@example.com".to_string()) && emails.contains(&"new@example.com".to_string()),
        "{emails:?}"
    );
    assert!(e.store.get_session_for_account(&e.account_id).is_some(), "Alice stays signed in");
}

static NOTIFY_LMTP_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

fn notification_dir_config(c: &mut AppConfig) {
    invitation_dir_config(c);
    c.lmtp_host = Some("127.0.0.1".into());
    c.lmtp_port = NOTIFY_LMTP_PORT.load(std::sync::atomic::Ordering::SeqCst);
    c.lmtp_recipient = "{login}".into();
}

#[tokio::test]
async fn accepting_an_invitation_notifies_the_user_by_mail() {
    let (port, mut deliveries) = crate::fetch::lmtp::tests::fake_server("250 2.0.0 OK\r\n").await;
    NOTIFY_LMTP_PORT.store(port, std::sync::atomic::Ordering::SeqCst);
    let idp = mock_idp().await;
    let e = env_with(notification_dir_config).await;
    let provider = create_provider(&e, "example", &idp.issuer).await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let token = invitation_token(created.json["inviteUrl"].as_str().unwrap());
    idp.set_extra(json!({ "sub": "notify-subject", "email": "new@example.com", "email_verified": true }));
    let flow = start_invitation(&e, &token, &idp).await;
    let answer = callback(&e, "example", &flow, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers.get("location").unwrap(), "/mail");

    let (commands, data) = tokio::time::timeout(std::time::Duration::from_secs(5), deliveries.recv())
        .await
        .expect("notification delivery timed out")
        .expect("notification delivered");
    assert!(commands.iter().any(|c| c == "RCPT TO:<new@example.com>"), "{commands:?}");
    let message = String::from_utf8_lossy(&data);
    assert!(message.contains("Subject: Your Rave account was linked to single sign-on"), "{message}");
    assert!(message.contains("new@example.com"), "{message}");
}

#[tokio::test]
async fn invitation_preconditions_are_checked_before_the_rate_limit() {
    let e = env_with(invitation_dir_config).await;
    let provider = create_provider(&e, "example", "https://idp.example").await;
    assert_eq!(provider.status, StatusCode::OK, "{}", provider.json);
    for _ in 0..30 {
        let bad = call(
            &e.app,
            "POST",
            "/api/admin/invitations",
            &e.session,
            Some(json!({ "login": "not-an-address", "providerId": "example" })),
        )
        .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.json);
    }
    let created = call(
        &e.app,
        "POST",
        "/api/admin/invitations",
        &e.session,
        Some(json!({ "login": "new@example.com", "providerId": "example" })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.json);
    let id = created.json["invitation"]["id"].as_str().unwrap().to_string();
    for _ in 0..30 {
        let missing = call(
            &e.app,
            "POST",
            "/api/admin/invitations/does-not-exist/resend",
            &e.session,
            Some(json!({})),
        )
        .await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.json);
    }
    let resent = call(
        &e.app,
        "POST",
        &format!("/api/admin/invitations/{id}/resend"),
        &e.session,
        Some(json!({})),
    )
    .await;
    assert_eq!(resent.status, StatusCode::OK, "{}", resent.json);
}
