/// Pre-built transport configuration for IMAP and SMTP connections.
///
/// Built once at startup from AppConfig. Routes and clients extract this from
/// axum extensions instead of handling certs or connection addresses themselves.
/// All TLS cert loading, trust store setup, and connect-address resolution
/// happens here so nothing leaks into HTTP or business logic layers.
use lettre::transport::smtp::client::TlsParameters;

use crate::auth::session::ServerEndpoint;
use crate::config::AppConfig;
use crate::imap::client::ImapCredentials;
use crate::smtp::client::SmtpCredentials;

pub struct MailTransport {
    /// Pre-built TLS connector for IMAP. Includes any custom CA cert.
    /// Used by RealImapClient for all server connections.
    pub imap_connector: async_native_tls::TlsConnector,

    /// TCP address for IMAP connections. May differ from the IMAP hostname
    /// when the server cannot reach its own public IP (hairpin NAT).
    /// The IMAP hostname is still used for TLS SNI.
    pub imap_connect_host: String,

    /// TCP address for SMTP connections. Same hairpin NAT rationale.
    /// The SMTP hostname is still used for TLS SNI and Message-ID.
    pub smtp_connect_host: String,

    /// Pre-built TLS parameters for SMTP. Includes any custom CA cert.
    /// None when SMTP host is not configured or TLS params fail to build.
    pub smtp_tls_params: Option<TlsParameters>,

    /// The configured IMAP server (host, port, TLS): the only one
    /// `imap_connect_host` stands in for. A login for any other server
    /// (ALLOW_CUSTOM_MAIL_SERVERS), even with the same hostname on another
    /// port or TLS setting, connects to its own host, never to the
    /// configured server's address.
    pub imap_host: Option<String>,
    pub imap_port: u16,
    pub imap_tls: bool,

    /// The configured SMTP host (SMTP_HOST, else IMAP_HOST), port and TLS:
    /// the only one `smtp_connect_host` and `smtp_tls_params` are for.
    pub smtp_host: Option<String>,
    pub smtp_port: u16,
    pub smtp_tls: bool,

    /// Policy for custom (not configured) servers, checked at every connect.
    pub allow_private_hosts: bool,
    pub imap_allowed_ports: Vec<u16>,
}

/// Whether `imap` is the configured IMAP server (IMAP_HOST, IMAP_PORT, TLS).
pub fn is_configured_imap(config: &AppConfig, imap: &ServerEndpoint) -> bool {
    config.imap_host.as_deref().is_some_and(|h| same_host(h.trim(), imap.host.trim()))
        && imap.port == config.imap_port
        && imap.tls == config.tls_enabled
}

impl ServerEndpoint {
    /// An IMAP login to this server.
    pub fn imap_login(&self, email: &str, password: &str) -> ImapCredentials {
        ImapCredentials { host: self.host.clone(), port: self.port, tls: self.tls, email: email.to_string(), password: password.to_string() }
    }

    /// The server of an IMAP login.
    pub fn of_imap(creds: &ImapCredentials) -> Self {
        ServerEndpoint { host: creds.host.clone(), port: creds.port, tls: creds.tls }
    }
}

/// Whether two hostnames name the same server (case and a trailing dot aside).
fn same_host(a: &str, b: &str) -> bool {
    a.trim_end_matches('.').eq_ignore_ascii_case(b.trim_end_matches('.'))
}

impl MailTransport {
    pub fn from_config(config: &AppConfig) -> Self {
        // Load extra CA cert from disk once. Warn and continue with system
        // roots if the path is missing or the cert is malformed.
        let extra_ca = crate::extra_ca::ExtraCa::load(config.tls_ca_cert_path.as_deref());

        // Build the IMAP TLS connector.
        let imap_connector = crate::extra_ca::imap_connector(extra_ca.as_ref());

        let imap_host = config.imap_host.as_deref().unwrap_or("localhost");
        let smtp_host_ref = config.smtp_host.as_deref().unwrap_or(imap_host);

        let imap_connect_host = config
            .imap_connect_host
            .clone()
            .unwrap_or_else(|| imap_host.to_string());

        let smtp_connect_host = config
            .smtp_connect_host
            .clone()
            .unwrap_or_else(|| smtp_host_ref.to_string());

        // Build SMTP TLS params, adding the same CA cert if provided.
        let smtp_tls_params = config.smtp_host.as_deref().and_then(|smtp_host| {
            match crate::extra_ca::smtp_params(extra_ca.as_ref(), smtp_host) {
                Ok(params) => Some(params),
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to build SMTP TLS params, falling back to lettre defaults");
                    None
                }
            }
        });

        Self {
            imap_connector,
            imap_connect_host,
            smtp_connect_host,
            smtp_tls_params,
            imap_host: config.imap_host.clone(),
            imap_port: config.imap_port,
            imap_tls: config.tls_enabled,
            smtp_host: config.smtp_host.clone().or_else(|| config.imap_host.clone()),
            smtp_port: config.smtp_port,
            smtp_tls: config.tls_enabled,
            allow_private_hosts: config.fetch_allow_private_hosts,
            imap_allowed_ports: crate::config::parse_ports(&config.fetch_allowed_ports),
        }
    }

    /// Where an IMAP login connects: the configured connect address for the
    /// configured server, else the custom server resolved and checked once
    /// (all addresses, private refused unless allowed).
    pub async fn imap_connect_target(
        &self,
        host: &str,
        port: u16,
        tls: bool,
    ) -> Result<crate::imap::connection::ConnectTarget, crate::net_guard::ServerCheckError> {
        if matches!(&self.imap_host, Some(configured) if same_host(configured, host) && port == self.imap_port && tls == self.imap_tls) {
            return Ok(crate::imap::connection::ConnectTarget::Host(self.imap_connect_host.clone()));
        }
        match crate::net_guard::check_server_addresses(host, port, self.allow_private_hosts, &self.imap_allowed_ports).await? {
            Some(addrs) => Ok(crate::imap::connection::ConnectTarget::Addrs(addrs)),
            None => Ok(crate::imap::connection::ConnectTarget::Host(host.trim().to_string())),
        }
    }

    /// TCP address for an SMTP login to `host`:`port` (see [`Self::imap_connect_host_for`]).
    pub fn smtp_connect_host_for<'a>(&'a self, host: &'a str, port: u16, tls: bool) -> &'a str {
        match &self.smtp_host {
            Some(configured) if same_host(configured, host) && port == self.smtp_port && tls == self.smtp_tls => &self.smtp_connect_host,
            _ => host,
        }
    }

    /// The SMTP login for a mailbox login to `imap` with `email`/`password`:
    /// the configured SMTP server (SMTP_HOST) when `imap` is the configured
    /// IMAP server, else `own_smtp`, the server that login signed in with.
    /// `None` when neither is known: the password is never sent to the
    /// configured server on behalf of a login for another one.
    pub async fn smtp_login(
        &self,
        config: &AppConfig,
        imap: &ServerEndpoint,
        own_smtp: Option<&ServerEndpoint>,
        email: &str,
        password: &str,
    ) -> Result<Option<SmtpCredentials>, crate::error::AppError> {
        let (host, port, tls) = if is_configured_imap(config, imap) {
            let Some(host) = config.smtp_host.clone() else { return Ok(None) };
            (host, config.smtp_port, config.tls_enabled)
        } else {
            let Some(own) = own_smtp.filter(|s| !s.host.trim().is_empty()) else { return Ok(None) };
            (own.host.clone(), own.port, own.tls)
        };
        let configured_smtp = config.is_configured_smtp(&host, port, tls);
        let mut creds = SmtpCredentials {
            connect_host: if configured_smtp {
                self.smtp_connect_host.clone()
            } else {
                self.smtp_connect_host_for(&host, port, tls).to_string()
            },
            connect_hosts: Vec::new(),
            tls_params: if configured_smtp {
                self.smtp_tls_params.clone()
            } else {
                self.smtp_tls_params_for(&host, port, tls)
            },
            host: host.clone(),
            port,
            tls,
            email: email.to_string(),
            password: password.to_string(),
            starttls: None,
            xoauth2: false,
        };
        if !configured_smtp {
            if !tls {
                return Err(crate::error::AppError::BadRequest(
                    "Only encrypted (TLS) connections can be used to another mail server".to_string(),
                ));
            }
            let addrs = crate::smtp::identity::check_server(&host, port, config.fetch_allow_private_hosts).await?;
            crate::smtp::identity::pin(&mut creds, addrs.as_deref())?;
        }
        Ok(Some(creds))
    }

    /// Pre-built SMTP TLS parameters, which name the configured SMTP host:
    /// only for that host, port and TLS setting (others get the defaults
    /// for their own name).
    pub fn smtp_tls_params_for(&self, host: &str, port: u16, tls: bool) -> Option<TlsParameters> {
        match &self.smtp_host {
            Some(configured) if same_host(configured, host) && port == self.smtp_port && tls == self.smtp_tls => self.smtp_tls_params.clone(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use std::io::Write;

    fn base_config() -> AppConfig {
        AppConfig {
            imap_host: Some("mail.example.com".to_string()),
            smtp_host: Some("mail.example.com".to_string()),
            ..AppConfig::test_defaults()
        }
    }

    #[test]
    fn connect_host_defaults_to_imap_host() {
        let t = MailTransport::from_config(&base_config());
        assert_eq!(t.imap_connect_host, "mail.example.com");
        assert_eq!(t.smtp_connect_host, "mail.example.com");
    }

    #[test]
    fn connect_host_override_takes_precedence() {
        let mut config = base_config();
        config.imap_connect_host = Some("127.0.0.1".to_string());
        config.smtp_connect_host = Some("127.0.0.1".to_string());
        let t = MailTransport::from_config(&config);
        assert_eq!(t.imap_connect_host, "127.0.0.1");
        assert_eq!(t.smtp_connect_host, "127.0.0.1");
    }

    #[tokio::test]
    async fn connect_override_is_only_for_the_configured_server() {
        let mut config = base_config();
        config.imap_connect_host = Some("127.0.0.1".to_string());
        config.smtp_connect_host = Some("127.0.0.2".to_string());
        config.fetch_allow_private_hosts = true;
        config.fetch_allowed_ports = format!("{},{}", config.imap_port, config.imap_port.wrapping_add(1).max(1));
        let t = MailTransport::from_config(&config);
        let (ip, itls) = (config.imap_port, config.tls_enabled);
        let (sp, stls) = (config.smtp_port, config.tls_enabled);
        let host = |target: crate::imap::connection::ConnectTarget| match target {
            crate::imap::connection::ConnectTarget::Host(h) => h,
            crate::imap::connection::ConnectTarget::Addrs(_) => panic!("expected a host"),
        };
        assert_eq!(host(t.imap_connect_target("MAIL.example.com.", ip, itls).await.unwrap()), "127.0.0.1");
        assert_eq!(host(t.imap_connect_target("imap.other.example", ip, itls).await.unwrap()), "imap.other.example");
        // Another port or TLS setting on the same host is another server.
        assert_eq!(host(t.imap_connect_target("mail.example.com", ip.wrapping_add(1).max(1), itls).await.unwrap()), "mail.example.com");
        assert_eq!(host(t.imap_connect_target("mail.example.com", ip, !itls).await.unwrap()), "mail.example.com");
        assert_eq!(t.smtp_connect_host_for("mail.example.com", sp, stls), "127.0.0.2");
        assert_eq!(t.smtp_connect_host_for("smtp.other.example", sp, stls), "smtp.other.example");
        assert_eq!(t.smtp_connect_host_for("mail.example.com", sp, !stls), "mail.example.com");
        assert!(t.smtp_tls_params_for("mail.example.com", sp, stls).is_some());
        assert!(t.smtp_tls_params_for("smtp.other.example", sp, stls).is_none());
        // No configured server: every login connects to its own host.
        config.imap_host = None;
        config.smtp_host = None;
        let t = MailTransport::from_config(&config);
        assert_eq!(host(t.imap_connect_target("imap.own.example", ip, itls).await.unwrap()), "imap.own.example");
        assert_eq!(t.smtp_connect_host_for("smtp.own.example", sp, stls), "smtp.own.example");
    }

    #[tokio::test]
    async fn custom_imap_target_is_checked_pinned_and_refuses_other_ports() {
        let mut config = base_config();
        config.imap_host = Some("127.0.0.1".to_string());
        config.imap_connect_host = Some("127.0.0.1".to_string());
        config.fetch_allowed_ports = config.imap_port.to_string();
        let t = MailTransport::from_config(&config);
        // The configured server uses its configured connect address without
        // resolving it again.
        assert!(matches!(
            t.imap_connect_target("127.0.0.1", config.imap_port, config.tls_enabled).await.unwrap(),
            crate::imap::connection::ConnectTarget::Host(_)
        ));
        // Another port of the same host is a custom server: it is resolved and
        // checked, never sent to the configured address.
        let other_port = config.imap_port.wrapping_add(1).max(1);
        assert_eq!(
            t.imap_connect_target("127.0.0.1", other_port, config.tls_enabled).await.unwrap_err(),
            crate::net_guard::ServerCheckError::PortNotAllowed(other_port)
        );
        config.fetch_allowed_ports = format!("{},{}", config.imap_port, other_port);
        let t = MailTransport::from_config(&config);
        assert_eq!(
            t.imap_connect_target("127.0.0.1", other_port, config.tls_enabled).await.unwrap_err(),
            crate::net_guard::ServerCheckError::PrivateHost
        );
        // Public hosts are pinned to the whole checked address list.
        config.fetch_allowed_ports = "993".to_string();
        let t = MailTransport::from_config(&config);
        match t.imap_connect_target("8.8.8.8", 993, true).await.unwrap() {
            crate::imap::connection::ConnectTarget::Addrs(addrs) => {
                assert!(!addrs.is_empty());
                assert!(addrs.iter().all(|a| a.port() == 993));
                assert!(addrs.iter().any(|a| a.ip().to_string() == "8.8.8.8"));
            }
            _ => panic!("checked custom server must pin its addresses"),
        }
    }

    #[tokio::test]
    async fn smtp_login_follows_the_server_signed_in_to() {
        let mut config = base_config();
        config.fetch_allow_private_hosts = true;
        let t = MailTransport::from_config(&config);
        let ep = |h: &str, port: u16| ServerEndpoint { host: h.into(), port, tls: true };
        let configured = ep("mail.example.com", config.imap_port);
        let own_smtp = ep("smtp.own.example", 465);
        // The configured server: the configured SMTP host.
        let c = t.smtp_login(&config, &configured, Some(&own_smtp), "a@x", "pw").await.unwrap().unwrap();
        assert_eq!((c.host.as_str(), c.connect_host.as_str()), ("mail.example.com", "mail.example.com"));
        // Another server: its own SMTP host, never the configured one.
        let other = ep("imap.own.example", 993);
        let c = t.smtp_login(&config, &other, Some(&own_smtp), "a@x", "pw").await.unwrap().unwrap();
        assert_eq!((c.host.as_str(), c.connect_host.as_str(), c.port), ("smtp.own.example", "smtp.own.example", 465));
        assert!(c.tls_params.is_none());
        assert!(t.smtp_login(&config, &other, None, "a@x", "pw").await.unwrap().is_none(), "unknown SMTP: nothing");
        // Same host on another port is another server too.
        assert!(t.smtp_login(&config, &ep("mail.example.com", 143), None, "a@x", "pw").await.unwrap().is_none());
    }

    #[test]
    fn no_smtp_host_gives_none_tls_params() {
        let mut config = base_config();
        config.smtp_host = None;
        let t = MailTransport::from_config(&config);
        assert!(t.smtp_tls_params.is_none());
    }

    #[test]
    fn smtp_host_set_gives_some_tls_params() {
        let t = MailTransport::from_config(&base_config());
        assert!(t.smtp_tls_params.is_some());
    }

    #[test]
    fn missing_cert_path_does_not_panic() {
        let mut config = base_config();
        config.tls_ca_cert_path = Some("/nonexistent/cert.pem".to_string());
        // Should not panic, falls back gracefully
        let t = MailTransport::from_config(&config);
        // SMTP params still built (without the extra cert)
        assert!(t.smtp_tls_params.is_some());
    }

    #[test]
    fn invalid_cert_content_does_not_panic() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "this is not a pem certificate").unwrap();
        let mut config = base_config();
        config.tls_ca_cert_path = Some(file.path().to_str().unwrap().to_string());
        // Should not panic
        let _ = MailTransport::from_config(&config);
    }
}
