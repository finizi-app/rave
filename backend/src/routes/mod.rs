pub mod admin;
pub mod app_tokens;
pub mod asset_links;
pub mod attachments;
pub mod badge;
#[cfg(feature = "matrix")]
pub mod chat;
#[cfg(feature = "matrix")]
pub mod chat_actions;
#[cfg(feature = "matrix")]
pub mod chat_history;
#[cfg(feature = "matrix")]
pub mod chat_compose;
#[cfg(feature = "matrix")]
pub mod chat_direct;
#[cfg(feature = "matrix")]
pub mod chat_links;
#[cfg(feature = "matrix")]
pub mod chat_media;
#[cfg(feature = "matrix")]
pub mod chat_new;
#[cfg(feature = "matrix")]
pub mod chat_search;
#[cfg(feature = "matrix")]
pub mod chat_source;
#[cfg(feature = "matrix")]
pub mod chat_notify;
#[cfg(feature = "matrix")]
pub mod chat_profile;
#[cfg(feature = "matrix")]
pub mod chat_timeline;
#[cfg(feature = "matrix")]
pub mod chat_typing;
#[cfg(feature = "matrix")]
pub mod chat_kept;
pub mod auth;
pub mod oidc;
pub mod avatars;
#[cfg(feature = "matrix")]
pub mod boards;
pub mod mfa;
pub mod calendar;
pub mod calendar_caldav;
pub mod calendar_graph;
pub mod calendar_subscriptions;
pub mod sso;
#[cfg(feature = "stickers")]
pub mod stickers;
pub mod contact_groups;
pub mod contact_merge;
pub mod contacts;
pub mod activity_log;
pub mod display_preferences;
pub mod recent_searches;
pub mod saved_searches;
pub mod templates;
pub(crate) mod draft_paths;
pub mod drafts;
pub mod export_notice;
pub mod fetch_accounts;
pub mod files;
pub mod files_chat;
pub mod files_immich;
pub mod files_import;
pub mod files_share;
pub mod filter_suggestions;
pub mod filters;
pub mod folder_mgmt;
pub mod folders;
pub mod health;
pub mod identities;
pub mod identity_smtp;
pub mod image_proxy;
pub mod internal;
pub mod link_proxy;
pub mod messages;
pub mod notification_preferences;
pub mod oauth_bounce;
pub mod outbox;
#[cfg(test)]
pub(crate) mod probe;
pub mod follow_up;
pub mod mute;
pub mod quota;
mod registry;
pub mod relay_senders;
pub mod remote_images;
pub mod search;
pub mod notebook;
pub mod notebook_capture;
pub mod search_all;
pub mod pgp;
pub mod push;
pub mod google_calendar;
pub mod task_comments;
pub mod task_seen;
pub mod tasks;
pub mod video_preview;
pub mod task_marks;
pub mod send;
pub mod shared_mailboxes;
pub mod share_target;
pub mod sessions;
pub mod setup;
pub mod status;
pub mod snooze;
pub mod spam;
pub mod bulk_jobs;
pub mod tag_admin;
pub mod tags;
pub(crate) mod untrusted;
pub mod vacation;
pub mod auto_empty;
pub mod webhooks;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, header};
use axum::routing::get;
use axum::{Extension, Router, middleware};
use ipnet::IpNet;
use tower_governor::GovernorError;
use tower_governor::key_extractor::KeyExtractor;
use tower_http::CompressionLevel;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

#[cfg(test)]
use crate::auth::session::ServerEndpoint;
use crate::auth::session::SessionStore;
use crate::config::AppConfig;
use crate::imap::client::ImapClient;
use crate::mail_transport::MailTransport;
use crate::link_proxy::LinkProxySecret;
use crate::mfa::crypto::MfaCrypto;
use crate::mfa::passkey::PasskeyService;
use crate::realtime::events::EventBus;
use crate::realtime::idle::IdleManager;
use crate::smtp::client::SmtpClient;
pub(crate) use registry::{Demo, RateLimits, Routes};

/// Parse a comma-separated list of CIDR strings into IpNet values.
///
/// Bare addresses without a prefix length (e.g. "127.0.0.1") are accepted and
/// normalized to host networks (/32 for IPv4, /128 for IPv6). Entries that are
/// neither valid CIDRs nor valid IP addresses are logged and skipped so a typo
/// degrades gracefully (falls back to socket IP) rather than crashing startup.
fn parse_trusted_proxies(raw: &str) -> Vec<IpNet> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| {
            if let Ok(net) = s.parse::<IpNet>() {
                return Some(net);
            }
            if let Ok(addr) = s.parse::<IpAddr>() {
                return Some(IpNet::from(addr));
            }
            tracing::warn!(entry = s, "TRUSTED_PROXIES: unrecognised entry, skipping");
            None
        })
        .collect()
}

/// How the client's address is found behind a proxy: the proxies in
/// `TRUSTED_PROXIES`, and the header named by `CLIENT_IP_HEADER` (lower
/// case), if any.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClientIpRule {
    trusted: Vec<IpNet>,
    header: Option<String>,
}

impl ClientIpRule {
    pub(crate) fn from_config(config: &AppConfig) -> Self {
        Self::new(&config.trusted_proxies, &config.client_ip_header)
    }

    fn new(trusted: &str, header: &str) -> Self {
        let header = header.trim().to_ascii_lowercase();
        let header = (!header.is_empty() && header != "x-forwarded-for").then_some(header);
        ClientIpRule { trusted: parse_trusted_proxies(trusted), header }
    }

    fn is_trusted(&self, ip: &IpAddr) -> bool {
        let ip = canonical(*ip);
        self.trusted.iter().any(|net| net.contains(&ip))
    }
}

/// An IPv4-mapped IPv6 address as the IPv4 address it is.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// The client's IP address for a request.
///
/// Forwarded headers are only read when the TCP connection came from a
/// proxy in `TRUSTED_PROXIES`; otherwise (or with none configured) the
/// socket peer address is used.
///
/// `X-Forwarded-For` is read from the right: each proxy appends the address
/// it saw, so the entries left of the last trusted proxy's are whatever the
/// client sent. The first address from the right that is not a trusted proxy
/// is the client. A header named by `CLIENT_IP_HEADER` (for example
/// `X-Real-IP`, set by the proxy) is read instead when configured: the proxy
/// must set it, replacing any the client sent. Without that setting
/// `X-Real-IP` is ignored (a proxy that passes it on unchanged would let the
/// client choose its address).
fn client_ip(rule: &ClientIpRule, socket_ip: Option<IpAddr>, headers: &HeaderMap) -> IpAddr {
    let Some(socket) = socket_ip else { return IpAddr::V4(Ipv4Addr::LOCALHOST) };
    if !rule.is_trusted(&socket) {
        return socket;
    }
    if let Some(name) = &rule.header {
        // One value, set by the proxy (several would be the client's too).
        let mut values = headers.get_all(name.as_str()).iter();
        if let (Some(v), None) = (values.next(), values.next())
            && let Some(ip) = v.to_str().ok().and_then(parse_forwarded_ip)
        {
            return ip;
        }
    }
    // Every X-Forwarded-For line, in order, read from the right.
    let hops: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let mut client = socket;
    let mut used = false;
    for hop in hops.iter().rev() {
        let Some(ip) = parse_forwarded_ip(hop) else {
            // Not an address (garbage, or `unknown`): nothing left of it can be believed.
            break;
        };
        used = true;
        if !rule.is_trusted(&ip) {
            return ip;
        }
        client = ip;
    }
    if real_ip_hint_due(rule, used, headers) {
        warn_real_ip_once();
    }
    client
}

/// One address of a forwarded header: a bare IPv4 or IPv6 address, or one
/// with a port (`192.0.2.1:5678`, `[2001:db8::1]:443`) or in brackets
/// (`[2001:db8::1]`), as some proxies write them. An IPv4-mapped IPv6
/// address is its IPv4 address.
fn parse_forwarded_ip(s: &str) -> Option<IpAddr> {
    let s = s.trim();
    let ip = s
        .parse::<IpAddr>()
        .ok()
        .or_else(|| s.parse::<SocketAddr>().ok().map(|a| a.ip()))
        .or_else(|| s.strip_prefix('[')?.strip_suffix(']')?.parse::<IpAddr>().ok())?;
    Some(canonical(ip))
}

/// Whether a request from a trusted proxy suggests `CLIENT_IP_HEADER` is
/// missing: no usable `X-Forwarded-For`, but an `X-Real-IP`, and no header
/// configured (so every client would look like the proxy).
fn real_ip_hint_due(rule: &ClientIpRule, used_forwarded_for: bool, headers: &HeaderMap) -> bool {
    rule.header.is_none() && !used_forwarded_for && headers.contains_key("x-real-ip")
}

/// Logged once per process: see [`real_ip_hint_due`].
fn warn_real_ip_once() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "a request from a trusted proxy has X-Real-IP but no usable X-Forwarded-For: every client \
             counts as the proxy's address. Have the proxy set X-Forwarded-For, or set \
             CLIENT_IP_HEADER=X-Real-IP (the proxy must then overwrite any X-Real-IP the client sent)"
        );
    });
}

/// Extractor for the client's IP address (see `client_ip`), trusting
/// forwarded headers per the configured `TRUSTED_PROXIES`.
pub(crate) struct ClientIp(pub IpAddr);

impl<S> axum::extract::FromRequestParts<S> for ClientIp
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        let socket_ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        let rule = parts.extensions.get::<Arc<AppConfig>>().map(|c| ClientIpRule::from_config(c)).unwrap_or_default();
        Ok(ClientIp(client_ip(&rule, socket_ip, &parts.headers)))
    }
}

/// Whether the connection came from a proxy in `TRUSTED_PROXIES`, so that
/// its forwarded headers (`X-Forwarded-Host`, ...) may be believed; the
/// same rule as `client_ip`.
pub(crate) struct FromTrustedProxy(pub bool);

impl<S> axum::extract::FromRequestParts<S> for FromTrustedProxy
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        let socket_ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        let rule = parts.extensions.get::<Arc<AppConfig>>().map(|c| ClientIpRule::from_config(c)).unwrap_or_default();
        Ok(FromTrustedProxy(socket_ip.is_some_and(|ip| rule.is_trusted(&ip))))
    }
}

/// Whether the cookies set in answer to this request get `Secure`
/// (COOKIE_SECURE, see [`secure_cookies`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct SecureCookies(pub bool);

impl<S> axum::extract::FromRequestParts<S> for SecureCookies
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        // No config: the safe answer.
        let Some(config) = parts.extensions.get::<Arc<AppConfig>>() else { return Ok(SecureCookies(true)) };
        let socket_ip = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0.ip());
        let trusted = socket_ip.is_some_and(|ip| ClientIpRule::from_config(config).is_trusted(&ip));
        Ok(SecureCookies(secure_cookies(config, trusted, &parts.headers)))
    }
}

/// Whether cookies set in answer to a request get `Secure`.
///
/// COOKIE_SECURE=true / false decide alone. With `auto` (the default) the
/// question is whether the browser reached Rave over https, and any sign of
/// that is enough: WEBAUTHN_RP_ORIGIN is https (the address people open Rave
/// on), the proxy says so in `X-Forwarded-Proto` or `Forwarded: proto=`, or
/// the page that sent the request is https (`Origin`, `Referer`). Only a
/// request with none of them (plain http straight to Rave, or through a
/// proxy that says http) gets cookies without `Secure`.
///
/// Headers only ever add `Secure`, never take it away, so a forged one
/// cannot weaken anyone's cookies: it changes only the answer to the
/// request that carries it (whose sender could read that answer anyway),
/// and a cookie wrongly marked `Secure` over http is merely not kept. That
/// is also why a forwarded https from a peer outside TRUSTED_PROXIES still
/// counts (a proxy missing from TRUSTED_PROXIES must not cost its users the
/// flag); it is logged once, as the proxy should be listed.
pub(crate) fn secure_cookies(config: &AppConfig, from_trusted_proxy: bool, headers: &HeaderMap) -> bool {
    match config.cookie_secure_mode() {
        crate::config::CookieSecure::Always => true,
        crate::config::CookieSecure::Never => false,
        crate::config::CookieSecure::Auto => {
            if config.public_origin_is_https() || page_is_https(headers) {
                return true;
            }
            if forwarded_https(headers) {
                if !from_trusted_proxy {
                    warn_untrusted_https_once();
                }
                return true;
            }
            false
        }
    }
}

/// A proxy's word that the browser's connection was https:
/// `X-Forwarded-Proto` (any entry, as a chain of proxies lists one each) or
/// `Forwarded: proto=https` (RFC 7239).
pub(crate) fn forwarded_https(headers: &HeaderMap) -> bool {
    let values = |name: &str| headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect::<Vec<_>>();
    let xfp = values("x-forwarded-proto")
        .into_iter()
        .any(|v| v.split(',').any(|p| p.trim().eq_ignore_ascii_case("https")));
    let forwarded = values("forwarded").into_iter().any(|v| {
        v.split([',', ';']).any(|pair| {
            let mut kv = pair.splitn(2, '=');
            let (k, val) = (kv.next().unwrap_or("").trim(), kv.next().unwrap_or("").trim().trim_matches('"'));
            k.eq_ignore_ascii_case("proto") && val.eq_ignore_ascii_case("https")
        })
    });
    xfp || forwarded
}

/// The page that sent the request is https: its `Origin` (sent by browsers
/// on every POST, PUT, DELETE and cross-origin fetch) or `Referer`.
fn page_is_https(headers: &HeaderMap) -> bool {
    let https = |name: header::HeaderName| {
        headers.get(name).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim().get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")))
    };
    https(header::ORIGIN) || https(header::REFERER)
}

/// Logged once per process: see [`secure_cookies`].
fn warn_untrusted_https_once() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            "a request with X-Forwarded-Proto/Forwarded https came from an address outside TRUSTED_PROXIES: \
             its cookies are Secure all the same, but list the proxy in TRUSTED_PROXIES so Rave sees the \
             clients' addresses"
        );
    });
}

/// The cookie mode in effect, for the log at start.
pub fn log_cookie_mode(config: &AppConfig) {
    match config.cookie_secure_mode() {
        crate::config::CookieSecure::Always => tracing::info!("Cookies: always Secure (COOKIE_SECURE=true)"),
        crate::config::CookieSecure::Never => tracing::warn!(
            "Cookies: never Secure (COOKIE_SECURE=false); sessions can leak over plain http. \
             Use COOKIE_SECURE=auto unless something in front of Rave needs this"
        ),
        crate::config::CookieSecure::Auto if config.public_origin_is_https() => {
            tracing::info!("Cookies: Secure (COOKIE_SECURE=auto, WEBAUTHN_RP_ORIGIN is https)")
        }
        crate::config::CookieSecure::Auto => tracing::info!(
            "Cookies: COOKIE_SECURE=auto, Secure on requests that came over https (X-Forwarded-Proto, \
             Forwarded, or an https Origin/Referer), without Secure on plain http"
        ),
    }
}

/// Per-IP key extractor for rate limiting, keyed by `client_ip`; an IPv6
/// address by its /64 (one host usually has the whole prefix to pick from).
#[derive(Debug, Clone)]
pub(crate) struct RealIpKeyExtractor {
    rule: ClientIpRule,
}

/// The rate-limit key of `ip`: itself for IPv4, its /64 for IPv6.
pub(crate) fn rate_limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        },
        v4 => v4,
    }
}

impl KeyExtractor for RealIpKeyExtractor {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<Self::Key, GovernorError> {
        let socket_ip = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci: &ConnectInfo<SocketAddr>| ci.0.ip());

        Ok(rate_limit_key(client_ip(&self.rule, socket_ip, req.headers())))
    }
}

/// All application-level services passed into the router at startup.
///
/// Add new services here rather than adding more parameters to `create_router`.
/// Tests build an `AppServices` with `test_services(...)` and override only
/// the fields they care about using struct update syntax.
#[derive(Clone)]
pub struct AppServices {
    pub config: Arc<AppConfig>,
    pub transport: Arc<MailTransport>,
    pub store: Arc<SessionStore>,
    pub imap_client: Arc<dyn ImapClient>,
    pub smtp_client: Arc<dyn SmtpClient>,
    pub http_client: Arc<reqwest::Client>,
    pub search_engine: Arc<crate::search::engine::SearchEngine>,
    pub event_bus: Arc<EventBus>,
    pub idle_manager: Arc<IdleManager>,
    pub sync_worker_manager: Arc<crate::realtime::worker::SyncWorkerManager>,
    pub outbox_worker_manager: Arc<crate::realtime::outbox_worker::OutboxWorkerManager>,
    pub mfa_crypto: Arc<MfaCrypto>,
    pub passkey_service: Arc<PasskeyService>,
    pub link_proxy_secret: Option<Arc<LinkProxySecret>>,
    pub draft_locks: Arc<drafts::DraftLocks>,
    pub db_pool_manager: Arc<crate::db::pool::DbPoolManager>,
    /// DATA_DIR/server.sqlite: users and the administrators' log.
    pub server_db: Arc<crate::db::server::ServerDb>,
    /// Other accounts; `None` when FETCH_ACCOUNTS_ENABLED is off.
    pub fetch: Option<Arc<crate::fetch::FetchService>>,
    /// Administrators' re-authentications and rate limits.
    pub admin: Arc<admin::AdminState>,
    /// Office attachment previews; `None` without OFFICE_CONVERTER_URL.
    pub office_preview: Option<Arc<crate::office_preview::OfficePreview>>,
    /// AI agents (MCP): where the mail login comes from, per-token limits.
    pub mcp: Arc<crate::mcp::McpState>,
}

/// Lets handlers take a single `AppServices` param instead of one `Extension<Arc<X>>`
/// per service they need. All fields below are layered unconditionally on the
/// outer router in `create_router` except `link_proxy_secret`, which is optional.
impl<S> axum::extract::FromRequestParts<S> for AppServices
where
    S: Send + Sync,
{
    type Rejection = axum::response::Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        use axum::response::IntoResponse;

        macro_rules! ext {
            ($ty:ty) => {
                Extension::<$ty>::from_request_parts(parts, state)
                    .await
                    .map(|Extension(v)| v)
                    .map_err(IntoResponse::into_response)?
            };
        }

        Ok(AppServices {
            config: ext!(Arc<AppConfig>),
            transport: ext!(Arc<MailTransport>),
            store: ext!(Arc<SessionStore>),
            imap_client: ext!(Arc<dyn ImapClient>),
            smtp_client: ext!(Arc<dyn SmtpClient>),
            http_client: ext!(Arc<reqwest::Client>),
            search_engine: ext!(Arc<crate::search::engine::SearchEngine>),
            event_bus: ext!(Arc<EventBus>),
            idle_manager: ext!(Arc<IdleManager>),
            sync_worker_manager: ext!(Arc<crate::realtime::worker::SyncWorkerManager>),
            outbox_worker_manager: ext!(Arc<crate::realtime::outbox_worker::OutboxWorkerManager>),
            mfa_crypto: ext!(Arc<MfaCrypto>),
            passkey_service: ext!(Arc<PasskeyService>),
            link_proxy_secret: Extension::<Arc<LinkProxySecret>>::from_request_parts(parts, state)
                .await
                .ok()
                .map(|Extension(v)| v),
            draft_locks: ext!(Arc<drafts::DraftLocks>),
            db_pool_manager: ext!(Arc<crate::db::pool::DbPoolManager>),
            server_db: ext!(Arc<crate::db::server::ServerDb>),
            fetch: ext!(Option<Arc<crate::fetch::FetchService>>),
            admin: ext!(Arc<admin::AdminState>),
            office_preview: ext!(Option<Arc<crate::office_preview::OfficePreview>>),
            mcp: ext!(Arc<crate::mcp::McpState>),
        })
    }
}

/// Every route of the app with what the demo allows on it: the API below
/// `/api` and the pages around it (the fallback, the web app's files, and
/// the outer layers are `create_router`'s).
fn app_routes(config: &AppConfig) -> Routes {
    let limits = RateLimits::new(RealIpKeyExtractor { rule: ClientIpRule::from_config(config) });

    let api_router = Routes::new()
        // Without a session.
        .merge(health::routes())
        .merge(setup::routes(&limits))
        .merge(files_share::public_routes(&limits))
        .merge(image_proxy::routes())
        .merge(link_proxy::routes())
        .merge(oidc::public_routes(&limits))
        .merge(badge::routes())
        .merge(crate::mcp::public_routes(&limits))
        .nest("/auth", auth::routes(&limits))
        .nest("/admin", admin::routes(&limits))
        // WebSocket route — auth is handled inside the handler via cookie,
        // so it bypasses CSRF and auth_guard middleware.
        .route("/ws", get(crate::realtime::ws::ws_handler))
        // Signed in (session and CSRF), and in Settings → Security
        // re-authentication and rate limits for changes to signing in.
        .merge(mfa::routes(&limits))
        .merge(files::save_routes())
        .merge(folders::routes())
        .merge(messages::routes())
        .merge(spam::routes())
        .merge(snooze::routes())
        .merge(mute::routes())
        .merge(follow_up::routes())
        .merge(send::routes())
        .merge(outbox::routes())
        .merge(drafts::routes())
        .merge(attachments::routes())
        .merge(search::routes())
        .merge(search_all::routes())
        .merge(recent_searches::routes())
        .merge(saved_searches::routes())
        .merge(templates::routes())
        .merge(tags::routes())
        .merge(tag_admin::routes())
        .merge(bulk_jobs::routes())
        .merge(identities::routes())
        .merge(identity_smtp::routes())
        .merge(avatars::routes())
        .merge(relay_senders::routes())
        .merge(display_preferences::routes())
        .merge(remote_images::routes())
        .merge(notification_preferences::routes())
        .merge(filters::routes())
        .merge(filter_suggestions::routes())
        .merge(push::routes())
        .merge(status::routes())
        .merge(vacation::routes())
        .merge(auto_empty::routes())
        .merge(activity_log::routes())
        .merge(fetch_accounts::routes())
        .merge(quota::routes())
        .merge(export_notice::routes())
        .merge(pgp::routes())
        .merge(app_tokens::routes())
        .merge(crate::mcp::routes())
        .merge(webhooks::routes())
        .merge(contact_groups::routes())
        .merge(contacts::routes())
        .merge(contact_merge::routes())
        .merge(calendar::routes())
        .merge(google_calendar::routes())
        .merge(calendar_subscriptions::routes())
        .merge(calendar_caldav::routes())
        .merge(tasks::routes())
        .merge(task_marks::routes())
        .merge(task_comments::routes())
        .merge(task_seen::routes())
        .merge(calendar_graph::routes())
        .merge(files::routes())
        .merge(files_chat::routes())
        .merge(files_immich::routes())
        .merge(files_import::routes())
        .merge(files_share::routes())
        .merge(notebook::routes())
        .merge(notebook_capture::routes());

    #[cfg(feature = "stickers")]
    let api_router = api_router.merge(stickers::routes());

    // Matrix chat.
    #[cfg(feature = "matrix")]
    let api_router = api_router
        .merge(chat::routes())
        .merge(chat_history::routes())
        .merge(chat_typing::routes())
        .merge(chat_compose::routes())
        .merge(chat_profile::routes())
        .merge(chat_media::routes())
        .merge(chat_actions::routes())
        .merge(chat_source::routes())
        .merge(chat_search::routes())
        .merge(chat_kept::routes())
        .merge(chat_notify::routes())
        .merge(chat_direct::routes())
        .merge(chat_links::routes())
        .merge(chat_new::routes())
        .merge(boards::routes());

    // Outermost, after every merge (stickers and chat too): bring back
    // persisted sessions before any route looks them up. Merged after this
    // layer, the chat routes answered "session expired" to the first request
    // after a restart, and the web app then signed the account out.
    let api_router = api_router.layer(middleware::from_fn(crate::auth::middleware::restore_sessions));

    // The mail app is exported as mail.html next to a mail/ directory, so ServeDir would
    // redirect /mail to /mail/ and then fall back to the start page, which redirects to
    // /mail again on the client; serve the page itself so a reload keeps the URL (and the
    // view in its hash) as it is.
    let mail_page = Path::new(&config.static_dir).join("mail.html");
    // The SSO invitation onboarding page: reads the token from the address.
    // no-store, no-referrer, noindex so a shared link is not cached or leaked.
    let onboarding_page = Path::new(&config.static_dir).join("onboarding.html");
    let onboarding_routes = Routes::new()
        .route_service("/onboarding", ServeFile::new(&onboarding_page))
        .route_service("/onboarding/", ServeFile::new(&onboarding_page))
        .layer(middleware::from_fn(files_share::public_layer));
    // A public link's page (#118): the web app's share page, which reads the
    // token from the address. no-store, no-referrer, noindex.
    let share_page = Path::new(&config.static_dir).join("share.html");
    let share_routes = Routes::new()
        .route_service("/s/{token}", ServeFile::new(&share_page))
        .layer(middleware::from_fn(files_share::public_layer));
    Routes::new()
        .nest("/api", api_router)
        .route_service("/mail", ServeFile::new(&mail_page))
        .route_service("/mail/", ServeFile::new(&mail_page))
        .merge(onboarding_routes)
        .merge(share_routes)
        // Android share sheet; normally answered by the service worker (sw.js).
        .route("/share-target", get(share_target::share_get).post(share_target::share_post))
        // OAuth discovery for MCP clients (crate::mcp::oauth; 404 when off).
        .route("/.well-known/oauth-protected-resource", get(crate::mcp::oauth::protected_resource))
        .route("/.well-known/oauth-protected-resource/api/mcp", get(crate::mcp::oauth::protected_resource))
        .route("/.well-known/oauth-authorization-server", get(crate::mcp::oauth::authorization_server))
        .route("/.well-known/openid-configuration", get(crate::mcp::oauth::authorization_server))
        // Files over WebDAV (crate::webdav): app passwords (Basic), no
        // cookies, so no CSRF; bodies stream to the store (no body limit).
        .route("/dav", axum::routing::any(crate::webdav::handle))
        .route("/dav/", axum::routing::any(crate::webdav::handle))
        .route("/dav/{*rest}", axum::routing::any(crate::webdav::handle).layer(axum::extract::DefaultBodyLimit::disable()))
        // Calendar apps' discovery of the CalDAV server (crate::caldav_server; 404 when off).
        .route("/.well-known/caldav", axum::routing::any(crate::caldav_server::well_known))
        // Passkeys in the Android app (asset_links; 404 when passkeys are off).
        .route("/.well-known/assetlinks.json", get(asset_links::asset_links))
}

/// The routes' demo declarations (tests: the route table).
#[cfg(test)]
pub(crate) fn route_rules(config: &AppConfig) -> Vec<crate::demo::RouteRule> {
    app_routes(config).into_parts().1
}

pub fn create_router(svc: AppServices) -> Router {
    let AppServices {
        config,
        transport,
        store,
        imap_client,
        smtp_client,
        http_client,
        search_engine,
        event_bus,
        idle_manager,
        sync_worker_manager,
        outbox_worker_manager,
        mfa_crypto,
        passkey_service,
        link_proxy_secret,
        draft_locks,
        db_pool_manager,
        server_db,
        fetch,
        admin,
        office_preview,
        mcp,
    } = svc;
    let (app, rules) = app_routes(&config).into_parts();

    let index_path = Path::new(&config.static_dir).join("index.html");
    // The start page for a path that is no file of the web app (a page route
    // the app handles itself), but a plain 404 for build files and other
    // assets. A tab still running the previous build asks for chunks this
    // build no longer has: answered with the HTML page (200), the browser got
    // a script that does not parse (or a worker's importScripts failed)
    // instead of a load error the app can see, and the answer was even kept as
    // an immutable build file.
    let index_page = ServeFile::new(index_path);
    let app_page_fallback = tower::service_fn(move |req: axum::extract::Request| {
        use axum::response::IntoResponse;
        use tower::ServiceExt;
        let index_page = index_page.clone();
        async move {
            if is_asset_path(req.uri().path()) {
                return Ok::<_, std::convert::Infallible>(axum::http::StatusCode::NOT_FOUND.into_response());
            }
            Ok(index_page.oneshot(req).await?.into_response())
        }
    });
    let static_service = ServeDir::new(&config.static_dir).fallback(app_page_fallback);

    let demo_state = crate::demo::DemoState::new(&config, crate::demo::Policy::new(rules));
    let mut inner = app
        // Machine-to-machine surface for Iris (service token + workspace login).
        .nest("/internal", internal::router())
        // One-click sign-in from b4b (single-use Iris ticket).
        .merge(sso::router())
        .fallback_service(static_service)
        .layer(middleware::from_fn(static_cache_headers))
        .layer(middleware::from_fn({
            // Only the demo may be framed: its CSP says by whom (itself, and
            // the sites DEMO_FRAME_ANCESTORS names).
            let framing_allowed = demo_state.is_some();
            let csp_enabled = config.csp_enabled;
            move |req, next| deny_framing(framing_allowed, csp_enabled, req, next)
        }))
        .layer(middleware::from_fn({
            let csp = crate::csp::AppCsp::load(&config)
                .map(|c| {
                    let editor = config.office_editor();
                    Arc::new(
                        c.with_frame_ancestors(demo_state.as_ref().and_then(|d| d.frame_ancestors_directive()))
                            .with_frame_src(editor.as_ref().map(|e| e.origin.as_str())),
                    )
                });
            move |req, next| crate::csp::apply(csp.clone(), req, next)
        }));
    // DEMO_MODE: /demo opens the app (the start page signs in by itself), and
    // every request passes the demo's guard (outermost, before the CSP).
    if let Some(state) = demo_state {
        let base = config.base_path.clone().unwrap_or_default();
        inner = inner
            .route("/demo", get(move || async move { axum::response::Redirect::to(&format!("{base}/")) }))
            .layer(middleware::from_fn(move |req, next| crate::demo::guard(state.clone(), req, next)));
    }

    // If BASE_PATH is set (e.g. "/rav"), nest the entire app under that prefix.
    // OAuth discovery by path insertion (RFC 8414 §3.1, RFC 9728 §3.1) is
    // at the host's root, `/.well-known/<kind>/<base>`: routed here too, for
    // a proxy that sends those paths to Rave. So is assetlinks.json, which
    // Android looks for only at the root of the passkeys' domain, and
    // /.well-known/caldav, which calendar apps look for there.
    let router = match config.base_path.as_deref().map(|bp| bp.trim_end_matches('/')) {
        Some(bp) if !bp.is_empty() => Router::new()
            .route("/.well-known/assetlinks.json", get(asset_links::asset_links))
            // Calendar apps look at the host's root (RFC 6764), not below BASE_PATH.
            .route("/.well-known/caldav", axum::routing::any(crate::caldav_server::well_known))
            .route(&format!("/.well-known/oauth-authorization-server{bp}"), get(crate::mcp::oauth::authorization_server))
            .route(&format!("/.well-known/openid-configuration{bp}"), get(crate::mcp::oauth::authorization_server))
            .route(&format!("/.well-known/oauth-protected-resource{bp}/api/mcp"), get(crate::mcp::oauth::protected_resource))
            .nest(bp, inner),
        _ => inner,
    };

    let mut router = router
        .layer(Extension(idle_manager))
        .layer(Extension(sync_worker_manager))
        .layer(Extension(outbox_worker_manager))
        .layer(Extension(event_bus))
        .layer(Extension(smtp_client))
        .layer(Extension(http_client))
        .layer(Extension(search_engine))
        .layer(Extension(imap_client))
        .layer(Extension(store))
        .layer(Extension(transport))
        .layer(Extension(mfa_crypto))
        .layer(Extension(passkey_service))
        .layer(Extension(draft_locks))
        .layer(Extension(db_pool_manager))
        .layer(Extension(server_db))
        .layer(Extension(fetch))
        .layer(Extension(admin))
        .layer(Extension(office_preview))
        .layer(Extension(mcp))
        .layer(Extension(Arc::new(crate::auth::app_tokens::AppTokenState::default())))
        .layer(Extension(config.clone()))
        .layer(compression_layer())
        .layer(TraceLayer::new_for_http());

    if let Some(secret) = link_proxy_secret {
        router = router.layer(Extension(secret));
    }

    if config.environment == "development" {
        router.layer(CorsLayer::permissive())
    } else {
        router
    }
}

#[cfg(test)]
mod tests;

/// gzip or Brotli for API JSON and the web app's files (a message list or a JS
/// chunk shrinks to a fifth or less), chosen by the browser's Accept-Encoding.
/// Not for the WebSocket handshake, images (incl. the image proxy), media,
/// fonts or archives, which are already compressed, nor bodies under 32 bytes.
/// Level 4: Brotli's default (11) costs far too much CPU per request.
fn compression_layer() -> CompressionLayer<impl Predicate> {
    let predicate = DefaultPredicate::new()
        .and(NotForContentType::const_new("video/"))
        .and(NotForContentType::const_new("audio/"))
        .and(NotForContentType::const_new("font/woff"))
        .and(NotForContentType::const_new("application/zip"))
        .and(NotForContentType::const_new("application/gzip"))
        .and(NotForContentType::const_new("application/x-gzip"))
        .and(
            |status: axum::http::StatusCode,
             _: axum::http::Version,
             _: &axum::http::HeaderMap,
             _: &axum::http::Extensions| status != axum::http::StatusCode::SWITCHING_PROTOCOLS,
        );
    CompressionLayer::new()
        .quality(CompressionLevel::Precise(4))
        .compress_when(predicate)
}

/// No page of the web app may be framed by another site: `X-Frame-Options:
/// DENY` on every answer outside the API, on top of the CSP's
/// `frame-ancestors`. With `CSP_ENABLED=false` (which operators use to show
/// Rave in a frame of their own, e.g. a Home Assistant panel) only a page
/// opened with an app's OAuth request (`authorize` in the query, any path
/// or spelling, see `crate::mcp::oauth`) gets it: a site could otherwise lay
/// the consent dialog under its own page and get the user to click Allow.
/// The demo (DEMO_MODE, framed where its CSP says) goes without. A page
/// opened with an authorization request never sends it on as a Referer.
async fn deny_framing(framing_allowed: bool, csp_enabled: bool, req: axum::extract::Request, next: middleware::Next) -> axum::response::Response {
    let consent = req
        .uri()
        .query()
        .is_some_and(|q| url::form_urlencoded::parse(q.as_bytes()).any(|(k, _)| k == "authorize"));
    // Everything but the API, as the CSP (crate::csp::apply): the pages,
    // whatever their content type is said to be.
    let page = !req.uri().path().contains("/api/");
    let mut resp = next.run(req).await;
    // With CSP_ENABLED=false the operator may frame Rave on purpose (a Home
    // Assistant iframe panel): then only the consent page is refused.
    if page && !framing_allowed && (csp_enabled || consent) {
        resp.headers_mut().insert(header::X_FRAME_OPTIONS, axum::http::HeaderValue::from_static("DENY"));
    }
    if consent {
        resp.headers_mut().insert(header::REFERRER_POLICY, axum::http::HeaderValue::from_static("no-referrer"));
    }
    resp
}

/// Whether a path (below BASE_PATH) names a build file or another asset rather
/// than a page: anything under `/_next/`, and files with an asset extension.
fn is_asset_path(path: &str) -> bool {
    if path.starts_with("/_next/") || path.contains("/_next/static/") {
        return true;
    }
    let last = path.rsplit('/').next().unwrap_or("");
    let Some((_, ext)) = last.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "js" | "mjs" | "css" | "map" | "json" | "txt" | "wasm" | "woff" | "woff2" | "ttf" | "otf" | "png" | "jpg" | "jpeg"
            | "gif" | "webp" | "avif" | "svg" | "ico" | "webmanifest"
    )
}

/// Cache rules for the web app's files. Hashed build output under `/_next/static/`
/// never changes, so browsers may keep it for good; everything else (the pages,
/// sw.js, the manifest, icons) must be revalidated, or a browser guesses a cache
/// lifetime from Last-Modified and keeps running an old version after a deploy.
async fn static_cache_headers(req: axum::extract::Request, next: middleware::Next) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    if path.contains("/api/") || resp.headers().contains_key(axum::http::header::CACHE_CONTROL) {
        return resp;
    }
    // Only a build file that was found may be kept for good: a 404 for one an
    // older build asked for must not stick.
    let found = resp.status().is_success() || resp.status() == axum::http::StatusCode::NOT_MODIFIED;
    let value = if path.contains("/_next/static/") && found {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    resp.headers_mut()
        .insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static(value));
    resp
}


#[cfg(test)]
mod extractor_tests {
    use super::*;
    use std::net::SocketAddr;

    fn make_req(socket: Option<&str>, headers: &[(&str, &str)]) -> axum::http::Request<()> {
        let mut builder = axum::http::Request::builder();
        for (name, val) in headers {
            builder = builder.header(*name, *val);
        }
        let mut req = builder.body(()).unwrap();
        if let Some(s) = socket {
            let addr: SocketAddr = s.parse().unwrap();
            req.extensions_mut().insert(ConnectInfo(addr));
        }
        req
    }

    fn trusted() -> RealIpKeyExtractor {
        RealIpKeyExtractor { rule: ClientIpRule::new("10.0.0.1/32,172.28.0.0/24", "") }
    }

    fn with_header(header: &str) -> RealIpKeyExtractor {
        RealIpKeyExtractor { rule: ClientIpRule::new("10.0.0.1/32,172.28.0.0/24", header) }
    }

    fn untrusted() -> RealIpKeyExtractor {
        RealIpKeyExtractor { rule: ClientIpRule::default() }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    // --- extractor behaviour ---

    #[test]
    fn untrusted_socket_ignores_x_real_ip() {
        let ip = trusted().extract(&make_req(Some("1.2.3.4:1234"), &[("x-real-ip", "9.9.9.9")])).unwrap();
        assert_eq!(ip, "1.2.3.4".parse::<IpAddr>().unwrap());
    }

    /// The client sends X-Real-IP itself and a proxy that neither sets nor
    /// strips it (Caddy's default) passes it on. Before: believed, so each
    /// request chose its own address (rate limits, lockouts per source).
    #[test]
    fn x_real_ip_is_ignored_unless_configured() {
        let req = make_req(Some("10.0.0.1:1234"), &[("x-real-ip", "203.0.113.5"), ("x-forwarded-for", "198.51.100.9")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("198.51.100.9"));
        assert_eq!(with_header("X-Real-IP").extract(&req).unwrap(), ip("203.0.113.5"), "CLIENT_IP_HEADER=X-Real-IP");
        // Configured but missing (or sent twice): X-Forwarded-For as usual.
        let req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", "198.51.100.9")]);
        assert_eq!(with_header("X-Real-IP").extract(&req).unwrap(), ip("198.51.100.9"));
        let req = make_req(Some("10.0.0.1:1234"), &[("x-real-ip", "1.1.1.1"), ("x-real-ip", "2.2.2.2")]);
        assert_eq!(with_header("x-real-ip").extract(&req).unwrap(), ip("10.0.0.1"));
    }

    /// The client sends `X-Forwarded-For: <anything>` and the proxy appends
    /// the address it saw. Before: the leftmost entry, chosen by the client.
    #[test]
    fn x_forwarded_for_is_read_from_the_right() {
        let req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", "1.2.3.4, 203.0.113.5")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("203.0.113.5"));
        // Two trusted proxies in a row are skipped.
        let req = make_req(Some("172.28.0.3:1234"), &[("x-forwarded-for", "9.9.9.9, 203.0.113.5, 10.0.0.1")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("203.0.113.5"));
        // Several header lines count as one list, in order.
        let mut req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", "9.9.9.9")]);
        req.headers_mut().append("x-forwarded-for", "203.0.113.6".parse().unwrap());
        assert_eq!(trusted().extract(&req).unwrap(), ip("203.0.113.6"));
        // Only trusted proxies: the leftmost of them.
        let req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", "172.28.0.9")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("172.28.0.9"));
        // Garbage stops the walk at the last address believed.
        let req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", "203.0.113.5, unknown, 172.28.0.9")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("172.28.0.9"));
        // An IPv4-mapped proxy address is the IPv4 one.
        let req = make_req(Some("[::ffff:10.0.0.1]:1234"), &[("x-forwarded-for", "203.0.113.5")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("203.0.113.5"));
    }

    /// Some proxies write the address they saw with its port, or an IPv6
    /// one in brackets. Before: not an address, so the walk stopped and every
    /// client counted as the proxy.
    #[test]
    fn forwarded_addresses_with_ports_or_brackets_are_read() {
        for (entry, want) in [
            ("203.0.113.5:5678", "203.0.113.5"),
            ("[2001:db8::1]:443", "2001:db8::1"),
            ("[2001:db8::1]", "2001:db8::1"),
            ("[::ffff:203.0.113.5]:80", "203.0.113.5"),
        ] {
            let req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", entry)]);
            assert_eq!(client_ip(&trusted().rule, Some(ip("10.0.0.1")), req.headers()), ip(want), "{entry}");
        }
        // A trusted proxy's own entry with a port is skipped like a bare one.
        let req = make_req(Some("10.0.0.1:1234"), &[("x-forwarded-for", "203.0.113.5, 172.28.0.9:4433")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("203.0.113.5"));
        // CLIENT_IP_HEADER values too.
        let req = make_req(Some("10.0.0.1:1234"), &[("x-real-ip", "[2001:db8::7]:443")]);
        assert_eq!(client_ip(&with_header("X-Real-IP").rule, Some(ip("10.0.0.1")), req.headers()), ip("2001:db8::7"));
        // Still not addresses.
        for bad in ["unknown", "[2001:db8::1", "203.0.113.5:", "_hidden"] {
            assert_eq!(parse_forwarded_ip(bad), None, "{bad}");
        }
    }

    /// A trusted proxy that sends only X-Real-IP (without CLIENT_IP_HEADER)
    /// makes every client the proxy: that is worth a warning (logged once).
    #[test]
    fn x_real_ip_without_forwarded_for_is_pointed_out() {
        let headers = |h: &[(&str, &str)]| make_req(None, h).headers().clone();
        let rule = ClientIpRule::new("10.0.0.1/32", "");
        assert!(real_ip_hint_due(&rule, false, &headers(&[("x-real-ip", "203.0.113.5")])));
        assert!(!real_ip_hint_due(&rule, true, &headers(&[("x-real-ip", "203.0.113.5")])), "X-Forwarded-For was used");
        assert!(!real_ip_hint_due(&rule, false, &headers(&[])), "no X-Real-IP");
        let configured = ClientIpRule::new("10.0.0.1/32", "X-Real-IP");
        assert!(!real_ip_hint_due(&configured, false, &headers(&[("x-real-ip", "203.0.113.5")])), "configured");
        // The request itself is answered as before: the proxy's address.
        let req = make_req(Some("10.0.0.1:1234"), &[("x-real-ip", "203.0.113.5")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("10.0.0.1"));
        let req = make_req(Some("10.0.0.1:1234"), &[("x-real-ip", "203.0.113.5"), ("x-forwarded-for", "unknown")]);
        assert_eq!(trusted().extract(&req).unwrap(), ip("10.0.0.1"));
    }

    #[test]
    fn trusted_socket_no_headers_uses_socket_ip() {
        let ip = trusted().extract(&make_req(Some("10.0.0.1:1234"), &[])).unwrap();
        assert_eq!(ip, "10.0.0.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn no_connect_info_falls_back_to_loopback() {
        let ip = untrusted().extract(&make_req(None, &[("x-real-ip", "9.9.9.9")])).unwrap();
        assert_eq!(ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn empty_trusted_list_always_uses_socket_ip() {
        let ip = untrusted().extract(&make_req(Some("5.6.7.8:1234"), &[("x-real-ip", "9.9.9.9")])).unwrap();
        assert_eq!(ip, "5.6.7.8".parse::<IpAddr>().unwrap());
    }

    // --- parse_trusted_proxies ---

    #[test]
    fn parse_valid_cidrs() {
        let nets = parse_trusted_proxies("127.0.0.1/32,172.28.0.0/24");
        assert_eq!(nets.len(), 2);
    }

    #[test]
    fn parse_bare_ipv4_normalises_to_host() {
        let nets = parse_trusted_proxies("127.0.0.1");
        assert_eq!(nets.len(), 1);
        assert!(nets[0].contains(&"127.0.0.1".parse::<IpAddr>().unwrap()));
        assert!(!nets[0].contains(&"127.0.0.2".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn parse_bare_ipv6_normalises_to_host() {
        let nets = parse_trusted_proxies("::1");
        assert_eq!(nets.len(), 1);
        assert!(nets[0].contains(&"::1".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn parse_invalid_entry_skipped_valid_kept() {
        let nets = parse_trusted_proxies("not-an-ip,127.0.0.1/32");
        assert_eq!(nets.len(), 1);
    }

    #[test]
    fn parse_empty_string_returns_empty() {
        assert!(parse_trusted_proxies("").is_empty());
    }

    #[test]
    fn parse_whitespace_entries_ignored() {
        assert!(parse_trusted_proxies("  ,  ,  ").is_empty());
    }
}

