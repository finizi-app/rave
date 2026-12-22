//! SSO-only authentication policy through the real router.

use super::second_factor::{ADMIN, Auth, Env, PASSWORD, USER};
use super::*;
use crate::auth::session::AuthMethod;
use crate::auth::user_data::hash_email;
use crate::db::server::{OidcLink, OidcProviderRecord};
use serde_json::json;

fn oidc_auth_for(env: &Env, login: &str, subject: &str) -> Auth {
    let store = &env.services.store;
    let browser = store.create_browser();
    let endpoint = |host: &str, port| ServerEndpoint { host: host.to_string(), port, tls: false };
    let marker = crate::auth::oidc::encode_mail_secret("test", "https://idp.example", subject).unwrap();
    let (token, account) = store.add_account_to_browser(
        &browser,
        login.to_string(),
        marker,
        hash_email(login),
        endpoint("imap.example.com", env.imap_port),
        endpoint("smtp.example.com", 587),
    );
    store.set_auth_method(&account, AuthMethod::Oidc);
    env.services.admin.stamp_ago(&account, Duration::from_secs(1));
    (browser, account, token)
}

fn oidc_auth(env: &Env) -> Auth {
    oidc_auth_for(env, ADMIN, "admin-sub")
}

async fn seed_provider_record(env: &Env, id: &str, enabled: bool) {
    let now = chrono::Utc::now().timestamp();
    let provider = OidcProviderRecord {
        id: id.into(),
        display_name: format!("{id} IdP"),
        issuer: format!("https://{id}.example"),
        client_id: "client".into(),
        client_secret_sealed: None,
        redirect_uri: format!("http://localhost:3100/api/auth/oidc/{id}/callback"),
        scopes: "openid email profile offline_access".into(),
        enabled,
        trusted_admin_two_step: false,
        created_at: now,
        updated_at: now,
    };
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::save_oidc_provider(c, &provider)
    })
    .await
    .unwrap();
}

async fn seed_provider(env: &Env) {
    seed_provider_record(env, "test", true).await;
}

async fn seed_link_for(
    env: &Env,
    provider_id: &str,
    issuer: &str,
    login: &str,
    subject: &str,
    last_login_at: Option<i64>,
) {
    let link = OidcLink {
        provider_id: provider_id.into(),
        issuer: issuer.into(),
        subject: subject.into(),
        user_hash: hash_email(login),
        login: login.into(),
        email: Some(login.into()),
        refresh_sealed: Some(crate::auth::oidc::seal_refresh("refresh-1").unwrap()),
        last_login_at,
    };
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::save_oidc_link(c, &link, 100)
    })
    .await
    .unwrap();
}

async fn seed_link(env: &Env, last_login_at: Option<i64>) {
    seed_link_for(env, "test", "https://idp.example", ADMIN, "admin-sub", last_login_at).await;
}

fn provider_payload_id(id: &str, enabled: bool, issuer: &str) -> serde_json::Value {
    json!({
        "id": id,
        "displayName": format!("{id} IdP"),
        "issuer": issuer,
        "clientId": "client",
        "clientSecret": "",
        "redirectUri": format!("http://localhost:3100/api/auth/oidc/{id}/callback"),
        "scopes": "openid email profile offline_access",
        "enabled": enabled,
        "trustedAdminTwoStep": false,
    })
}

fn provider_payload(enabled: bool, issuer: &str) -> serde_json::Value {
    json!({
        "id": "test",
        "displayName": "Test IdP",
        "issuer": issuer,
        "clientId": "client",
        "clientSecret": "",
        "redirectUri": "http://localhost:3100/api/auth/oidc/test/callback",
        "scopes": "openid email profile offline_access",
        "enabled": enabled,
        "trustedAdminTwoStep": false,
    })
}

#[tokio::test]
async fn sso_only_requires_linked_admin_login_blocks_local_login_and_protects_lockout() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_link(&env, None).await;
    let admin = oidc_auth(&env);

    let (status, body) = env.send("GET", "/api/admin/sso/policy", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["currentAdminQualified"], false);
    assert_eq!(body["canEnable"], false);
    assert_eq!(body["currentSessionOidc"], true);

    // A password session cannot enable SSO-only, even with a linked account.
    let password_admin = env.session(ADMIN);
    let local_user = env.plain_session(USER);
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&password_admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_PRECONDITION")), "{body}");

    // Linking alone does not qualify; a successful SSO sign-in does.
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_PRECONDITION")), "{body}");

    let now = chrono::Utc::now().timestamp();
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::record_oidc_link_login(c, "test", "https://idp.example", "admin-sub", None, now)
    })
    .await
    .unwrap();
    let (status, body) = env.send("GET", "/api/admin/sso/policy", Some(&admin), None).await;
    assert_eq!((status, body["currentAdminQualified"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    assert_eq!(body["canEnable"], true);
    assert_eq!(body["enabledProviders"], 1);
    assert_eq!(body["directoryConfigured"], true);
    assert_eq!(body["publicUrlConfigured"], true);

    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    assert_eq!(body["ssoOnly"], true);

    // Existing local sessions are signed out; the SSO admin session stays.
    assert!(env.services.store.get_session_for_account(&password_admin.1).is_none());
    assert!(env.services.store.get_session_for_account(&local_user.1).is_none());
    assert!(env.services.store.get_session_for_account(&admin.1).is_some());

    // Local login methods are refused, while the public config reports SSO-only.
    let (status, body) = env.login(USER, PASSWORD, json!({})).await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("SSO_REQUIRED")), "{body}");
    let (status, body) = env
        .send("POST", "/api/auth/mfa/passkey/login/begin", None, Some(json!({ "email": USER })))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("SSO_REQUIRED")), "{body}");
    let (status, body) = env
        .send("POST", "/api/auth/mfa/passkey/login/complete", None, Some(json!({ "nonce": "n", "credential": {} })))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("SSO_REQUIRED")), "{body}");
    let (status, body) = env.send("GET", "/api/auth/providers", None, None).await;
    assert_eq!((status, body["ssoOnly"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    assert!(body.get("ssoOnlyOverride").is_none(), "the public providers answer keeps override admin-only: {body}");
    assert_eq!(body["providers"][0]["id"], "test");

    // Resetting a password is refused server-side too, not only hidden in the UI.
    let (status, body) = env
        .send("POST", "/api/admin/users/erik%40example.com/reset-password", Some(&admin), Some(json!({})))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("SSO_REQUIRED")), "{body}");

    // Disabling, changing the issuer of or deleting the only provider that
    // signs an administrator in is refused.
    let (status, body) = env
        .send(
            "PUT",
            "/api/admin/sso/providers/test",
            Some(&admin),
            Some(provider_payload(false, "https://idp.example")),
        )
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")), "{body}");
    let (status, body) = env
        .send(
            "PUT",
            "/api/admin/sso/providers/test",
            Some(&admin),
            Some(provider_payload(true, "https://idp2.example")),
        )
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")), "{body}");
    let (status, body) = env.send("DELETE", "/api/admin/sso/providers/test", Some(&admin), None).await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")), "{body}");

    // Unlinking the last administrator's SSO account is refused too.
    let (status, body) = env
        .send("POST", "/api/auth/oidc/test/unlink", Some(&admin), Some(json!({})))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")), "{body}");

    // Turning it off allows local sign-in again.
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": false })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(false)), "{body}");
    let (status, body) = env.login(USER, PASSWORD, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = env.send("GET", "/api/admin/log?limit=20", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let actions: Vec<&str> = body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"enable_sso_only"), "{actions:?}");
    assert!(actions.contains(&"disable_sso_only"), "{actions:?}");
}

#[tokio::test]
async fn sso_only_allows_unlinked_administrators_but_keeps_a_linked_one() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = format!("{ADMIN},frida@example.com");
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_link(&env, None).await;
    let now = chrono::Utc::now().timestamp();
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::record_oidc_link_login(c, "test", "https://idp.example", "admin-sub", None, now)
    })
    .await
    .unwrap();
    let admin = oidc_auth(&env);

    let (status, body) = env.send("GET", "/api/admin/sso/policy", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["canEnable"], true);
    assert_eq!(body["unlinkedAdmins"], json!(["frida@example.com"]));

    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    assert_eq!(body["unlinkedAdmins"], json!(["frida@example.com"]));

    // The only linked administrator still cannot remove their own link.
    let (status, body) = env
        .send("POST", "/api/auth/oidc/test/unlink", Some(&admin), Some(json!({})))
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")), "{body}");
}

#[tokio::test]
async fn disable_sso_only_override_allows_local_login_and_enabling_skips_session_revocation() {
    let mut env = Env::with(|c| {
        c.disable_sso_only = true;
        c.rave_admin_require_2fa = false;
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_link(&env, None).await;
    let now = chrono::Utc::now().timestamp();
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::record_oidc_link_login(c, "test", "https://idp.example", "admin-sub", None, now)
    })
    .await
    .unwrap();
    let admin = oidc_auth(&env);
    let local = env.plain_session(USER);

    let (status, body) = env.send("GET", "/api/auth/providers", None, None).await;
    assert_eq!((status, body["ssoOnly"].as_bool()), (StatusCode::OK, Some(false)), "{body}");
    assert!(body.get("ssoOnlyOverride").is_none(), "{body}");

    // Enabling while the override is active stores the setting but does not
    // sign local sessions out.
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!(
        (status, body["ssoOnly"].as_bool(), body["active"].as_bool(), body["override"].as_bool()),
        (StatusCode::OK, Some(true), Some(false), Some(true)),
        "{body}"
    );
    assert!(env.services.store.get_session_for_account(&local.1).is_some(), "local session survived with the override on");
    let stored = crate::db::server::with_server_db(&env.services.server_db, crate::db::server::sso_only).await.unwrap();
    assert!(stored, "the stored setting stays on; removing the environment variable restores it");
    let cutoff = crate::db::server::with_server_db(&env.services.server_db, crate::db::server::local_sessions_revoked_at)
        .await
        .unwrap();
    assert_eq!(cutoff, None, "enabling under the override does not revoke persisted local sessions either");

    let (status, body) = env.send("GET", "/api/auth/session", Some(&local), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The same session restored from disk after a restart (override still on).
    env.restart().await;
    let (status, body) = env.send("GET", "/api/auth/session", Some(&local), None).await;
    assert_eq!(status, StatusCode::OK, "a persisted local session survives enabling under the override: {body}");
    let (status, body) = env.login(USER, PASSWORD, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

#[tokio::test]
async fn persisted_sessions_under_the_policy_and_after_disabling() {
    let mut env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_link(&env, None).await;
    let now = chrono::Utc::now().timestamp();
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::record_oidc_link_login(c, "test", "https://idp.example", "admin-sub", None, now)
    })
    .await
    .unwrap();

    // Persisted local sessions from before the policy: restart so they are on
    // disk but not in memory when SSO-only is enabled.
    let old_local_active = env.plain_session(USER);
    let old_local_after_disable = env.plain_session(USER);
    env.restart().await;
    let admin = oidc_auth(&env);
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");

    // A restart after enabling: the OIDC session restores, the local one does not.
    env.restart().await;
    let (status, body) = env.send("GET", "/api/auth/session", Some(&old_local_active), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a persisted local session must not restore under SSO-only: {body}");
    let (status, body) = env.send("GET", "/api/auth/session", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "an OIDC session still restores under SSO-only: {body}");

    // Disabling the policy must not restore a session that predates enabling.
    env.services.admin.stamp_ago(&admin.1, Duration::from_secs(1));
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": false })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(false)), "{body}");
    let (status, body) = env.send("GET", "/api/auth/session", Some(&old_local_after_disable), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a pre-enable persisted session stays revoked after disabling: {body}");

    // A local session created after disabling restores normally.
    let fresh = env.plain_session(USER);
    env.restart().await;
    let (status, body) = env.send("GET", "/api/auth/session", Some(&fresh), None).await;
    assert_eq!(status, StatusCode::OK, "a session made after disabling restores: {body}");
}

#[tokio::test]
async fn directory_disabled_admin_is_ignored_by_the_lockout_check() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = format!("{ADMIN},frida@example.com");
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    env.set_directory_users(&[
        ("erik@example.com", false),
        ("frida@example.com", true),
        ("admin@example.com", false),
    ]);
    seed_provider(&env).await;
    let now = chrono::Utc::now().timestamp();
    seed_link(&env, Some(now)).await;
    seed_link_for(&env, "test", "https://idp.example", "frida@example.com", "frida-sub", Some(now)).await;
    let admin = oidc_auth(&env);

    let (status, body) = env.send("GET", "/api/admin/sso/policy", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["qualifyingAdmins"], 1, "the directory-disabled admin does not count: {body}");

    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    let (status, body) = env
        .send("POST", "/api/auth/oidc/test/unlink", Some(&admin), Some(json!({})))
        .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")),
        "frida is disabled in the directory and cannot be the remaining admin: {body}"
    );
}

#[tokio::test]
async fn concurrent_unlinks_leave_one_linked_administrator() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = format!("{ADMIN},frida@example.com");
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    env.set_directory_users(&[
        ("erik@example.com", false),
        ("frida@example.com", false),
        ("admin@example.com", false),
    ]);
    seed_provider(&env).await;
    let now = chrono::Utc::now().timestamp();
    seed_link(&env, Some(now)).await;
    seed_link_for(&env, "test", "https://idp.example", "frida@example.com", "frida-sub", Some(now)).await;
    let admin = oidc_auth(&env);
    let frida = oidc_auth_for(&env, "frida@example.com", "frida-sub");
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");

    let (first, second) = tokio::join!(
        env.send("POST", "/api/auth/oidc/test/unlink", Some(&admin), Some(json!({}))),
        env.send("POST", "/api/auth/oidc/test/unlink", Some(&frida), Some(json!({}))),
    );
    let results = [first, second];
    assert_eq!(results.iter().filter(|(status, _)| *status == StatusCode::OK).count(), 1, "{results:?}");
    let conflict = results
        .iter()
        .find(|(status, _)| *status == StatusCode::CONFLICT)
        .unwrap_or_else(|| panic!("one concurrent unlink must be refused: {results:?}"));
    assert_eq!(conflict.1["error"]["code"], "SSO_ADMIN_LOCKOUT", "{}", conflict.1);
    let links = crate::db::server::with_server_db(&env.services.server_db, |c| {
        crate::db::server::list_oidc_links_by_provider(c, "test")
    })
    .await
    .unwrap();
    assert_eq!(links.len(), 1, "one linked administrator remains");
}

#[tokio::test]
async fn disabling_one_of_two_providers_works_and_the_second_is_protected() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_provider_record(&env, "other", true).await;
    let now = chrono::Utc::now().timestamp();
    seed_link(&env, Some(now)).await;
    let admin = oidc_auth(&env);
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");

    env.reset_directory_requests();
    let (status, body) = env
        .send(
            "PUT",
            "/api/admin/sso/providers/other",
            Some(&admin),
            Some(provider_payload_id("other", false, "https://other.example")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "one of two providers can be disabled: {body}");
    assert_eq!(env.directory_list_requests(), 1, "the lockout check lists the directory once");

    env.reset_directory_requests();
    let (status, body) = env
        .send(
            "PUT",
            "/api/admin/sso/providers/test",
            Some(&admin),
            Some(provider_payload(false, "https://idp.example")),
        )
        .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")),
        "the last administrator provider cannot be disabled: {body}"
    );
    assert_eq!(env.directory_list_requests(), 1, "the lockout check lists the directory once");
}

#[tokio::test]
async fn enabling_policy_concurrently_with_disabling_the_only_provider_never_leaves_no_provider() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    let now = chrono::Utc::now().timestamp();
    seed_link(&env, Some(now)).await;
    let admin = oidc_auth(&env);

    let (enable, disable) = tokio::join!(
        env.send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true }))),
        env.send(
            "PUT",
            "/api/admin/sso/providers/test",
            Some(&admin),
            Some(provider_payload(false, "https://idp.example")),
        ),
    );
    assert_eq!(
        [enable.0, disable.0].iter().filter(|status| **status == StatusCode::OK).count(),
        1,
        "one change wins; enable={enable:?} disable={disable:?}"
    );
    let stored = crate::db::server::with_server_db(&env.services.server_db, crate::db::server::sso_only)
        .await
        .unwrap();
    let provider = crate::db::server::with_server_db(&env.services.server_db, |c| {
        crate::db::server::get_oidc_provider(c, "test")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!(stored && !provider.enabled), "SSO-only must never be stored with no enabled provider");
}

#[tokio::test]
async fn app_tokens_keep_working_after_enabling_sso_only() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_link(&env, None).await;
    let now = chrono::Utc::now().timestamp();
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::record_oidc_link_login(c, "test", "https://idp.example", "admin-sub", None, now)
    })
    .await
    .unwrap();
    let admin = oidc_auth(&env);
    let local = env.plain_session(USER);
    let (status, body) = env
        .send("POST", "/api/tokens", Some(&local), Some(json!({ "name": "badge reader" })))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let token = body["token"].as_str().unwrap().to_string();
    // A calendar app password (Settings → Security → Calendars on your phone).
    let calendar = crate::auth::app_tokens::mint();
    let (id, secret, hash) = (calendar.id.clone(), calendar.secret_sha256.clone(), hash_email(USER));
    crate::db::server::with_server_db(&env.services.server_db, move |conn| {
        let row = crate::db::app_tokens::NewToken {
            id: &id,
            user_hash: &hash,
            login: USER,
            name: "Phone",
            scope: crate::auth::app_tokens::SCOPE_CALENDAR_DAV,
            secret_sha256: &secret,
            created_at: chrono::Utc::now().timestamp(),
        };
        crate::db::app_tokens::create(conn, &row, 25)
    })
    .await
    .unwrap();

    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    assert!(env.services.store.get_session_for_account(&local.1).is_none());

    let req = Request::builder()
        .uri("/api/badge")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "app tokens (and so WebDAV/agent access) keep working");
    use base64::Engine;
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{}", calendar.token));
    let req = Request::builder()
        .method("PROPFIND")
        .uri(format!("/dav/calendars/{USER}/"))
        .header("authorization", format!("Basic {basic}"))
        .header("depth", "0")
        .body(Body::empty())
        .unwrap();
    let response = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::MULTI_STATUS, "and calendar app passwords (CalDAV)");
}

#[tokio::test]
async fn policy_payload_lists_directory_once_and_ignores_disabled_provider_links() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    let now = chrono::Utc::now().timestamp();
    seed_link(&env, Some(now)).await;
    seed_provider_record(&env, "other", false).await;
    seed_link_for(&env, "other", "https://other.example", USER, "erik-sub", None).await;
    let admin = oidc_auth(&env);

    env.reset_directory_requests();
    let (status, body) = env.send("GET", "/api/admin/sso/policy", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(env.directory_list_requests(), 1, "one directory listing per policy request");
    let unlinked = body["unlinkedUsers"].as_array().unwrap();
    assert!(
        unlinked.iter().any(|u| u == USER),
        "a link on a disabled provider does not count as linked: {body}"
    );

    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    env.reset_directory_requests();
    let (status, body) = env
        .send(
            "PUT",
            "/api/admin/sso/providers/test",
            Some(&admin),
            Some(provider_payload(false, "https://idp.example")),
        )
        .await;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some("SSO_ADMIN_LOCKOUT")), "{body}");
    assert_eq!(env.directory_list_requests(), 1, "one directory listing per lockout check");
}

#[tokio::test]
async fn create_login_session_rechecks_sso_only_before_creating_a_local_session() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    seed_link(&env, None).await;
    let now = chrono::Utc::now().timestamp();
    crate::db::server::with_server_db(&env.services.server_db, move |c| {
        crate::db::server::record_oidc_link_login(c, "test", "https://idp.example", "admin-sub", None, now)
    })
    .await
    .unwrap();
    let admin = oidc_auth(&env);
    let (status, body) = env
        .send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })))
        .await;
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");

    let body = crate::routes::auth::LoginRequest {
        email: USER.into(),
        password: PASSWORD.into(),
        remember: false,
        imap_host: None,
        imap_port: None,
        imap_tls: None,
        smtp_host: None,
        smtp_port: None,
        smtp_tls: None,
        browser_id: None,
        totp_code: None,
        passkey_assertion: None,
    };
    let server = crate::routes::auth::EffectiveServerConfig::build(&body, &env.services.config).unwrap();
    let client = crate::routes::sessions::ClientInfo { user_agent: String::new(), ip: "127.0.0.1".into() };
    let resolved = crate::users::login_case::Resolution {
        hash: hash_email(USER),
        exists: true,
        scope: crate::users::login_case::Scope::Configured,
    };
    let response = crate::routes::auth::create_login_session(
        body,
        server,
        &env.services,
        &client,
        &resolved,
        (AuthMethod::Password, None),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(env.services.store.user_sessions(&hash_email(USER)).is_empty());
}

#[tokio::test]
async fn local_sign_ins_share_the_policy_lock_and_policy_changes_wait_for_them() {
    let env = Env::with(|c| {
        c.rave_admin_require_2fa = false;
        c.rave_admins = ADMIN.to_string();
        c.sso_introspect_bind = Some("127.0.0.1:0".into());
        c.sso_introspect_secret_file = Some(format!("{}/sso-introspect.key", c.data_dir));
        crate::auth::oidc::init(c).unwrap();
    })
    .await;
    seed_provider(&env).await;
    let now = chrono::Utc::now().timestamp();
    seed_link(&env, Some(now)).await;
    let admin = oidc_auth(&env);

    // A local sign-in in flight holds the policy lock shared until its
    // session exists; another sign-in does not wait for it.
    let in_flight = crate::routes::oidc::policy::shared(&env.services.admin).await;
    let (status, body) = tokio::time::timeout(Duration::from_secs(30), env.login(USER, PASSWORD, json!({})))
        .await
        .expect("a local sign-in must not wait for another sign-in in flight");
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Enabling SSO-only waits for the sign-in in flight, then goes through.
    let enable = env.send("PUT", "/api/admin/sso/policy", Some(&admin), Some(json!({ "ssoOnly": true })));
    tokio::pin!(enable);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut enable).await.is_err(),
        "a policy change must wait for local sign-ins in flight"
    );
    drop(in_flight);
    let (status, body) = tokio::time::timeout(Duration::from_secs(30), enable).await.expect("the policy change completes");
    assert_eq!((status, body["active"].as_bool()), (StatusCode::OK, Some(true)), "{body}");
    // The session created before enabling was signed out by it.
    assert!(env.services.store.user_sessions(&hash_email(USER)).is_empty());
}
