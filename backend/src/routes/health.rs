use std::sync::Arc;

use axum::{Extension, Json};
use serde::Serialize;

use crate::config::AppConfig;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: String,
    /// Enabled optional capabilities on this server instance.
    pub capabilities: Vec<&'static str>,
    /// The push relay the Android app registers with (`NATIVE_PUSH_RELAY`);
    /// left out when native push is off. Public: the app reads it before sign-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_push_relay: Option<String>,
    /// The demo's "About Rave" link (`DEMO_HOME_URL`); only in demo mode,
    /// left out when not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub demo_home_url: Option<String>,
    /// Where the editors' bridge page is served (`OFFICE_EDITOR_URL`, the
    /// rave-office web origin); left out without it. Its origin is in the
    /// CSP's `frame-src` of every page anyway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub office_editor_url: Option<String>,
}

/// Handler for `GET /api/health`.
///
/// Returns `200 OK` with server status and the set of enabled capabilities.
pub async fn health_check(
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(fetch): Extension<Option<Arc<crate::fetch::FetchService>>>,
    Extension(office): Extension<Option<Arc<crate::office_preview::OfficePreview>>>,
) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        capabilities: capabilities(&config, fetch.is_some(), office.is_some()),
        native_push_relay: crate::native_push::relay_url(&config),
        demo_home_url: demo_home_url(&config),
        office_editor_url: config.office_editor().map(|e| e.url),
    })
}

/// `DEMO_HOME_URL`, in demo mode.
fn demo_home_url(config: &AppConfig) -> Option<String> {
    if !config.demo.mode {
        return None;
    }
    config.demo.home_url().ok().flatten()
}

/// The optional features this server has on.
/// Whether Files offers Immich: Files on, not the demo, and the service
/// ready (`immich::init` succeeded).
fn immich_offered(config: &AppConfig, ready: bool) -> bool {
    ready && config.files_enabled && !config.demo.mode
}

pub fn capabilities(config: &AppConfig, fetch: bool, office_preview: bool) -> Vec<&'static str> {
    let mut capabilities: Vec<&'static str> = Vec::new();
    if crate::image_proxy::global().is_some() {
        capabilities.push("image_proxy");
    }
    // Sender images from BIMI, Gravatar/Libravatar and site icons (AVATARS_ENABLED).
    if crate::avatars::global().is_some() {
        capabilities.push("avatars");
    }
    if config.pgp_enabled {
        capabilities.push("pgp");
    }
    if config.password_helper().is_some() {
        capabilities.push("password_change");
    }
    // Administration needs a user directory; who is an administrator is told
    // to signed-in users only (their account's isAdmin).
    if config.user_directory_command.is_some() {
        capabilities.push("admin");
    }
    if config.identity_smtp_enabled {
        capabilities.push("identity_smtp");
    }
    // A default outgoing server (SMTP_HOST): addresses without a route of
    // their own send through it. Without one they cannot send until one is chosen.
    if config.smtp_host.as_deref().is_some_and(|h| !h.trim().is_empty()) {
        capabilities.push("smtp_default");
    }
    // Only whether the feature is there: how this server delivers and what it
    // allows is told to signed-in users (GET /api/fetch-accounts), not to anyone.
    if fetch {
        capabilities.push("fetch_accounts");
    }
    // Push to the Android app through a relay (NATIVE_PUSH_RELAY).
    if crate::native_push::relay_url(config).is_some() {
        capabilities.push("native_push");
    }
    // Office attachments previewed as PDF (OFFICE_CONVERTER_URL, or from the
    // cache only with OFFICE_PREVIEW_CACHE_ONLY).
    if office_preview {
        capabilities.push("office_preview");
    }
    // HEIC/HEIF pictures previewed as JPEG (cargo feature `heic`).
    if crate::ocr::render::available() {
        capabilities.push("heic_preview");
    }
    // Frames of videos as thumbnails (ffmpeg installed: the all-in-one image).
    if crate::ocr::video::available() {
        capabilities.push("video_thumbs");
    }
    // Videos browsers cannot play (HEVC, 10-bit, HDR) converted to H.264 when
    // viewed (ffmpeg with ffprobe, x264 and zscale: the Rave images).
    if crate::video_transcode::available() {
        capabilities.push("video_transcode");
    }
    // Photoshop files (PSD/PSB) previewed as JPEG: their composite image, in every build.
    capabilities.push("psd_preview");
    // JPEG 2000 files (JP2/J2K) previewed as JPEG, in every build.
    capabilities.push("jp2_preview");
    // Files (FILES_ENABLED): My files, versions, the trash, Save to Files.
    if config.files_enabled {
        capabilities.push("files");
    }
    // Immich in Files (#99): with Files, never in the demo (the server
    // fetches from the user's Immich server), and only when it was set up
    // (a bad IMMICH_ALLOWED_PRIVATE_HOSTS leaves it off).
    if immich_offered(config, crate::immich::global().is_some()) {
        capabilities.push("immich");
    }
    // Files sharing (#118): public links, and sharing with users of this server.
    if config.files_public_links_on() {
        capabilities.push("files_public_links");
    }
    if config.files_sharing_on() {
        capabilities.push("files_sharing");
    }
    // Files over WebDAV (/dav/files/, app passwords); never in the demo.
    if config.files_enabled && !config.demo.mode {
        capabilities.push("files_webdav");
    }
    // Calendars over CalDAV (/dav/calendars/, calendar app passwords); never in the demo.
    if config.caldav_server_on() {
        capabilities.push("calendar_dav");
    }
    // Notes (NOTES_ENABLED, on by default): the notebook; not in the demo.
    if config.notebook_on() {
        capabilities.push("notebook");
    }
    // The editors (OFFICE_EDITOR_URL, beta): Edit in Files.
    if config.office_editor().is_some() {
        capabilities.push("office_editor");
    }
    // Calendar subscriptions (.ics / webcal:// URLs): the server fetches
    // them, so never in the demo.
    if !config.demo.mode {
        capabilities.push("calendar_subscriptions");
        capabilities.push("calendar_caldav");
    }
    // AI agents (MCP). In the demo the server refuses it, and the web shows
    // the section locked rather than hidden.
    if config.mcp_enabled || config.demo.mode {
        capabilities.push("mcp");
    }
    // Apps may connect to MCP with OAuth (claude.ai connectors); never in the demo.
    if crate::mcp::oauth::enabled(config) {
        capabilities.push("mcp_oauth");
    }
    // Outgoing webhooks (Settings → Webhooks); never in the demo.
    if config.webhooks_enabled && !config.demo.mode {
        capabilities.push("webhooks");
    }
    // DEMO_MODE: the web shows the demo banner, signs in by itself and
    // shows what the demo refuses disabled, with a note on why.
    if config.demo.mode {
        capabilities.push("demo");
    }
    capabilities
}


/// The health check (`routes::registry`): no session.
pub(crate) fn routes() -> crate::routes::Routes {
    crate::routes::Routes::new().route("/health", axum::routing::get(health_check))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    #[test]
    fn native_push_is_a_capability_when_a_relay_is_set() {
        let mut config = crate::config::AppConfig::test_defaults();
        assert!(!super::capabilities(&config, false, false).contains(&"native_push"));
        config.native_push_relay = Some("https://push.rave.example".into());
        assert!(super::capabilities(&config, false, false).contains(&"native_push"));
        assert_eq!(crate::native_push::relay_url(&config).as_deref(), Some("https://push.rave.example"));
    }

    #[test]
    fn the_demo_home_url_is_told_in_demo_mode_only() {
        let mut config = crate::config::AppConfig::test_defaults();
        config.demo.home_url = "https://rave.example.com/".into();
        assert_eq!(super::demo_home_url(&config), None);
        config.demo.mode = true;
        assert_eq!(super::demo_home_url(&config).as_deref(), Some("https://rave.example.com/"));
        config.demo.home_url = String::new();
        assert_eq!(super::demo_home_url(&config), None);
        config.demo.home_url = "javascript:alert(1)".into();
        assert_eq!(super::demo_home_url(&config), None);
    }

    #[test]
    fn files_is_a_capability_when_enabled() {
        let mut config = crate::config::AppConfig::test_defaults();
        assert!(!super::capabilities(&config, false, false).contains(&"files"));
        config.files_enabled = true;
        assert!(super::capabilities(&config, false, false).contains(&"files"));
    }

    #[test]
    fn notebook_is_a_capability_unless_off() {
        let mut config = crate::config::AppConfig::test_defaults();
        assert!(super::capabilities(&config, false, false).contains(&"notebook"), "on by default");
        config.demo.mode = true;
        assert!(super::capabilities(&config, false, false).contains(&"notebook"), "in the demo too");
        config.notes_enabled = false;
        assert!(!super::capabilities(&config, false, false).contains(&"notebook"));
    }

    #[test]
    fn immich_is_offered_with_files_when_it_was_set_up() {
        let mut config = crate::config::AppConfig::test_defaults();
        config.files_enabled = true;
        // Immich comes with Files, never in the demo, and not when its set-up failed.
        assert!(super::immich_offered(&config, true));
        assert!(!super::immich_offered(&config, false));
        config.demo.mode = true;
        assert!(!super::immich_offered(&config, true));
        config.demo.mode = false;
        config.files_enabled = false;
        assert!(!super::immich_offered(&config, true));
    }

    #[test]
    fn office_editor_is_a_capability_with_files_and_a_url() {
        let mut config = crate::config::AppConfig::test_defaults();
        config.office_editor_url = Some("https://office.example.com".into());
        assert!(!super::capabilities(&config, false, false).contains(&"office_editor"));
        config.files_enabled = true;
        assert!(super::capabilities(&config, false, false).contains(&"office_editor"));
    }

    #[test]
    fn office_preview_is_a_capability_when_a_converter_is_set() {
        let config = crate::config::AppConfig::test_defaults();
        assert!(!super::capabilities(&config, false, false).contains(&"office_preview"));
        assert!(super::capabilities(&config, false, true).contains(&"office_preview"));
    }

    use crate::routes::{AppServices, create_router};
    use crate::mfa::passkey::PasskeyService;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_check_returns_ok() {
        use std::time::Duration;
        use crate::auth::session::SessionStore;
        use crate::config::AppConfig;

        let data = tempfile::tempdir().unwrap();
        let data_dir = data.path().to_str().unwrap().to_string();
        let mfa_dir = tempfile::tempdir().unwrap();
        let config = Arc::new(AppConfig {
            host: "127.0.0.1".to_string(),
            data_dir: data_dir.clone(),
            static_dir: "nonexistent_static_dir".to_string(),
            allow_custom_mail_servers: true,
            avatars_enabled: false,
            push_subject: String::new(),
            ocr_enabled: false,
            files_public_links: true,
            mcp_oauth_enabled: true,
            ..AppConfig::test_defaults()
        });
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let transport = Arc::new(crate::mail_transport::MailTransport {
            imap_connector: async_native_tls::TlsConnector::new(),
            imap_connect_host: "127.0.0.1".to_string(),
            smtp_connect_host: "127.0.0.1".to_string(),
            smtp_tls_params: None,
            imap_host: None,
            imap_port: 993,
            imap_tls: true,
            smtp_host: None,
            smtp_port: 587,
            smtp_tls: true,
            allow_private_hosts: true,
            imap_allowed_ports: vec![993, 143],
        });
        let passkey_service = Arc::new(
            PasskeyService::from_config(&config).expect("test passkey_service"),
        );
        let imap_client: Arc<dyn crate::imap::client::ImapClient> =
            Arc::new(crate::imap::client::mock::MockImapClient::new());
        let smtp_client: Arc<dyn crate::smtp::client::SmtpClient> =
            Arc::new(crate::smtp::client::mock::MockSmtpClient::new());
        let search_engine = Arc::new(crate::search::engine::SearchEngine::new(
            std::path::PathBuf::from(&data_dir),
        ));
        let event_bus = Arc::new(crate::realtime::events::EventBus::new());
        let db_pool_manager = Arc::new(crate::db::pool::DbPoolManager::new(
            data_dir.clone(),
            4,
            Duration::from_secs(600),
            500,
        ));
        let sync_worker_manager = Arc::new(crate::realtime::worker::SyncWorkerManager::new(
            config.clone(),
            imap_client.clone(),
            event_bus.clone(),
            search_engine.clone(),
            smtp_client.clone(),
            transport.clone(),
            db_pool_manager.clone(),
        ));
        let outbox_worker_manager = Arc::new(crate::realtime::outbox_worker::OutboxWorkerManager::new(
            config.clone(),
            imap_client.clone(),
            smtp_client.clone(),
            transport.clone(),
            event_bus.clone(),
            db_pool_manager.clone(),
        ));
        let app = create_router(AppServices {
            config: config.clone(),
            transport,
            store,
            imap_client,
            smtp_client,
            http_client: Arc::new(reqwest::Client::new()),
            search_engine,
            event_bus,
            idle_manager: Arc::new(crate::realtime::idle::IdleManager::new()),
            sync_worker_manager,
            outbox_worker_manager,
            db_pool_manager,
            mfa_crypto: Arc::new(
                crate::mfa::crypto::MfaCrypto::from_data_dir(mfa_dir.path().to_str().unwrap())
                    .expect("test mfa_crypto"),
            ),
            passkey_service,
            link_proxy_secret: None,
            draft_locks: Arc::new(crate::routes::drafts::DraftLocks::new()),
            server_db: Arc::new(crate::db::server::ServerDb::open_in_memory()),
            fetch: None,
            admin: Default::default(),
            office_preview: None,
            mcp: Default::default(),
        });

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .expect("request should build"),
            )
            .await
            .expect("response should succeed");

        assert_eq!(response.status(), StatusCode::OK);

        let body = response
            .into_body()
            .collect()
            .await
            .expect("body should collect")
            .to_bytes();

        let json: serde_json::Value =
            serde_json::from_slice(&body).expect("body should be valid JSON");
        assert_eq!(json["status"], "ok");
        let mut expected = vec!["pgp", "identity_smtp"];
        // HEIC previews in a build with the decoders (feature `heic`).
        if crate::ocr::render::available() {
            expected.push("heic_preview");
        }
        // Video frames where ffmpeg is installed (CI runners have it).
        if crate::ocr::video::available() {
            expected.push("video_thumbs");
        }
        if crate::video_transcode::available() {
            expected.push("video_transcode");
        }
        // PSD previews come from the picture's composite in every build.
        expected.push("psd_preview");
        expected.push("jp2_preview");
        // Calendars over CalDAV, on by default (never in the demo).
        expected.push("calendar_dav");
        // Notes, on by default.
        expected.push("notebook");
        expected.extend(["calendar_subscriptions", "calendar_caldav", "mcp", "webhooks"]);
        assert_eq!(json["capabilities"], serde_json::json!(expected));
        // Not in the demo: subscriptions fetch from other servers.
        let mut demo = (*config).clone();
        demo.demo.mode = true;
        assert!(!super::capabilities(&demo, false, false).contains(&"calendar_subscriptions"));
        assert!(!super::capabilities(&demo, false, false).contains(&"calendar_caldav"));
        // Webhooks: never in the demo.
        assert!(!super::capabilities(&demo, false, false).contains(&"webhooks"));
        // CalDAV server: never in the demo, nor switched off.
        assert!(!super::capabilities(&demo, false, false).contains(&"calendar_dav"));
        let mut no_dav = (*config).clone();
        no_dav.caldav_server_enabled = false;
        assert!(!super::capabilities(&no_dav, false, false).contains(&"calendar_dav"));
        // MCP: told when on; in the demo too (its section shows locked there).
        demo.mcp_enabled = false;
        assert!(super::capabilities(&demo, false, false).contains(&"mcp"));
        let mut off = (*config).clone();
        off.mcp_enabled = false;
        assert!(!super::capabilities(&off, false, false).contains(&"mcp"));
        // OAuth: only with Rave's public address, with MCP on, and never in the demo.
        assert!(!super::capabilities(&config, false, false).contains(&"mcp_oauth"), "no WEBAUTHN_RP_ORIGIN");
        let mut public = (*config).clone();
        public.webauthn_rp_origin = Some("https://mail.example.com".into());
        assert!(super::capabilities(&public, false, false).contains(&"mcp_oauth"));
        off.webauthn_rp_origin = public.webauthn_rp_origin.clone();
        demo.webauthn_rp_origin = public.webauthn_rp_origin.clone();
        assert!(!super::capabilities(&off, false, false).contains(&"mcp_oauth"));
        assert!(!super::capabilities(&demo, false, false).contains(&"mcp_oauth"));
        let mut no_oauth = public.clone();
        no_oauth.mcp_oauth_enabled = false;
        assert!(!super::capabilities(&no_oauth, false, false).contains(&"mcp_oauth"));

        // With SMTP_HOST, addresses without a route of their own can send.
        let mut with_smtp = (*config).clone();
        with_smtp.smtp_host = Some("smtp.example.com".into());
        assert!(super::capabilities(&with_smtp, false, false).contains(&"smtp_default"));
        with_smtp.smtp_host = Some(" ".into());
        assert!(!super::capabilities(&with_smtp, false, false).contains(&"smtp_default"));
    }
}
