use tracing::warn;

use crate::error::ConnectError;

use super::error::ImapError;
use super::types::ImapCredentials;

// ---- Connection helper ----------------------------------------------------

/// Where an IMAP connection goes. `Host` lets the OS resolve/connect the
/// configured address or a custom host when private hosts are allowed;
/// `Addrs` is the checked address list resolved once for a custom server.
#[derive(Debug, Clone)]
pub(crate) enum ConnectTarget {
    Host(String),
    Addrs(Vec<std::net::SocketAddr>),
}

/// Connect to the target's TCP address(es), trying all checked addresses in
/// turn for `Addrs`.
pub(crate) async fn connect_tcp(target: &ConnectTarget, port: u16) -> Result<tokio::net::TcpStream, ConnectError> {
    let result = match target {
        ConnectTarget::Host(host) => tokio::net::TcpStream::connect((host.as_str(), port)).await,
        ConnectTarget::Addrs(addrs) => tokio::net::TcpStream::connect(&addrs[..]).await,
    };
    result.map_err(|e| ConnectError::from_io(&e))
}

/// Establish an authenticated IMAP session.
///
/// - `target`: TCP address(es) to connect to (may differ from `creds.host`
///   to avoid hairpin NAT, or be the checked list for a custom server). The
///   TLS SNI hostname is always `creds.host`.
/// - `tls_connector`: pre-built connector from `MailTransport`, already
///   includes any custom CA cert.
///
/// Returns a `Session` over a TLS stream (when `creds.tls` is true) or a
/// plain TCP stream.  Because the two stream types are different concrete
/// types we use an enum wrapper that implements the traits `async-imap`
/// requires (`tokio::io::AsyncRead + AsyncWrite + Unpin + Debug`).
pub(crate) async fn connect(
    creds: &ImapCredentials,
    target: &ConnectTarget,
    tls_connector: &async_native_tls::TlsConnector,
) -> Result<async_imap::Session<ImapStream>, ImapError> {
    // An SSO session holds a linked identity, never a mailbox password or a
    // provider token. Refresh the provider token and mint a short-lived Rave
    // mailbox token for Dovecot on every new connection.
    let endpoint = crate::auth::oidc::MailEndpoint::Imap {
        host: &creds.host,
        port: creds.port,
        tls: creds.tls,
    };
    let oauth = match crate::auth::oidc::mail_oauth_token(&creds.password, &creds.email, endpoint).await {
        Ok(token) => token,
        Err(crate::auth::oidc::MailOAuthError::AuthRefused(e)) => {
            warn!(error = %e, "SSO mailbox token refused");
            return Err(ImapError::AuthenticationFailed);
        }
        Err(crate::auth::oidc::MailOAuthError::Unavailable(e)) => {
            warn!(error = %e, "SSO mailbox token request failed transiently");
            return Err(ImapError::ConnectionFailed(ConnectError::Unreachable));
        }
    };
    let xoauth2 = oauth.is_some();
    let secret = oauth.unwrap_or_else(|| creds.password.clone());

    let connect_future = connect_tcp(target, creds.port);
    // 10 second timeout for the initial TCP connection
    let tcp = tokio::time::timeout(std::time::Duration::from_secs(10), connect_future)
        .await
        .map_err(|_| {
            warn!(host = creds.host, port = creds.port, "IMAP TCP connect timed out");
            ImapError::ConnectionFailed(ConnectError::Timeout)
        })?
        .map_err(|e| {
            warn!(error = %e, host = creds.host, port = creds.port, "IMAP TCP connect failed");
            ImapError::ConnectionFailed(e)
        })?;

    detect_dead_peer(&tcp);

    // TLS handshake and LOGIN: a server that accepts the connection and
    // then says nothing must not hold the caller.
    let login = async {
        if creds.tls {
            let tls_stream = tls_connector
                .connect(&creds.host, tcp)
                .await
                .map_err(|e| {
                    warn!(error = %e, host = creds.host, port = creds.port, "IMAP TLS handshake failed");
                    ImapError::ConnectionFailed(ConnectError::TlsHandshake)
                })?;
            let mut client = async_imap::Client::new(ImapStream::Tls(tls_stream));
            if xoauth2 {
                read_greeting(&mut client).await?;
            }
            login(client, &creds.email, &secret, xoauth2).await
        } else {
            let mut client = async_imap::Client::new(ImapStream::Plain(tcp));
            if xoauth2 {
                read_greeting(&mut client).await?;
            }
            login(client, &creds.email, &secret, xoauth2).await
        }
    };
    tokio::time::timeout(LOGIN_TIMEOUT, login).await.map_err(|_| {
        warn!(host = creds.host, port = creds.port, "IMAP TLS handshake or LOGIN timed out");
        ImapError::ConnectionFailed(ConnectError::Timeout)
    })?
}

/// TLS handshake plus LOGIN.
const LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Commands have no timeouts of their own (a large FETCH may take long), so
/// a connection whose other end went away (a server restarted behind NAT, a
/// suspended host) would hang its caller until the kernel gave up, which
/// can be a quarter of an hour. Keepalive probes find a silent peer while
/// waiting for an answer, and on Linux the user timeout fails a send nobody
/// acknowledges; both after about two minutes. A slow but live server is not
/// affected.
fn detect_dead_peer(tcp: &tokio::net::TcpStream) {
    let sock = socket2::SockRef::from(tcp);
    let keepalive = socket2::TcpKeepalive::new().with_time(std::time::Duration::from_secs(60));
    #[cfg(target_os = "linux")]
    let keepalive = keepalive.with_interval(std::time::Duration::from_secs(15)).with_retries(4);
    if let Err(e) = sock.set_tcp_keepalive(&keepalive) {
        tracing::debug!(error = %e, "IMAP: could not turn on TCP keepalive");
    }
    #[cfg(target_os = "linux")]
    if let Err(e) = sock.set_tcp_user_timeout(Some(std::time::Duration::from_secs(120))) {
        tracing::debug!(error = %e, "IMAP: could not set the TCP user timeout");
    }
}

/// Read the server greeting before the first command. The SASL handshake in
/// async-imap expects the next response after AUTHENTICATE to be its own
/// continuation; an unread greeting would make it wait forever.
async fn read_greeting(client: &mut async_imap::Client<ImapStream>) -> Result<(), ImapError> {
    match client.read_response().await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => {
            warn!("IMAP server closed connection before greeting");
            Err(ImapError::ConnectionFailed(ConnectError::Unreachable))
        }
        Err(e) => {
            warn!(error = %crate::error::describe_io(&e), "IMAP greeting read failed");
            Err(ImapError::ConnectionFailed(ConnectError::from_io(&e)))
        }
    }
}

/// A XOAUTH2 initial response: `user=<login>\x01auth=Bearer <token>\x01\x01`.
struct XOAuth2Authenticator<'a> {
    email: &'a str,
    access_token: &'a str,
    sent: bool,
}

impl async_imap::Authenticator for XOAuth2Authenticator<'_> {
    type Response = String;
    fn process(&mut self, _: &[u8]) -> Self::Response {
        if self.sent {
            // A continuation after the credentials is the server's XOAUTH2
            // error challenge. An empty response aborts the exchange instead
            // of sending the same credentials again.
            String::new()
        } else {
            self.sent = true;
            format!("user={}\x01auth=Bearer {}\x01\x01", self.email, self.access_token)
        }
    }
}

async fn login(
    client: async_imap::Client<ImapStream>,
    email: &str,
    secret: &str,
    xoauth2: bool,
) -> Result<async_imap::Session<ImapStream>, ImapError> {
    let result = if xoauth2 {
        client.authenticate("XOAUTH2", XOAuth2Authenticator { email, access_token: secret, sent: false }).await
    } else {
        client.login(email, secret).await
    };
    result.map_err(|(e, _)| classify_login_error(e))
}

/// Classify an `async_imap::error::Error` that occurred during LOGIN.
pub(crate) fn classify_login_error(err: async_imap::error::Error) -> ImapError {
    match err {
        async_imap::error::Error::No(_) => ImapError::AuthenticationFailed,
        async_imap::error::Error::Io(e) => {
            warn!(error = %crate::error::describe_io(&e), "IMAP I/O error during session login");
            ImapError::ConnectionFailed(ConnectError::from_io(&e))
        }
        async_imap::error::Error::ConnectionLost => {
            warn!("IMAP connection lost during session login");
            ImapError::ConnectionFailed(ConnectError::Unreachable)
        }
        other => {
            warn!(error = %other, "Unexpected IMAP error during session login");
            ImapError::ConnectionFailed(ConnectError::BadServerResponse)
        }
    }
}

/// Map a generic `async_imap` error to our `ImapError`.
pub(crate) fn map_imap_error(err: async_imap::error::Error) -> ImapError {
    match err {
        async_imap::error::Error::No(msg) => ImapError::ProtocolError(format!("NO: {msg}")),
        async_imap::error::Error::Io(e) => {
            warn!(error = %crate::error::describe_io(&e), "IMAP I/O error");
            ImapError::ConnectionFailed(ConnectError::from_io(&e))
        }
        async_imap::error::Error::ConnectionLost => {
            warn!("IMAP connection lost");
            ImapError::ConnectionFailed(ConnectError::Unreachable)
        }
        other => ImapError::ProtocolError(other.to_string()),
    }
}

// ---- Stream enum ----------------------------------------------------------

/// A wrapper enum so that `Session` can be generic over a single type
/// regardless of whether TLS is used.
#[derive(Debug)]
pub(crate) enum ImapStream {
    Tls(async_native_tls::TlsStream<tokio::net::TcpStream>),
    Plain(tokio::net::TcpStream),
}

impl tokio::io::AsyncRead for ImapStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for ImapStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_flush(cx),
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_imap::Authenticator;

    #[tokio::test]
    async fn xoauth2_authenticates_against_a_server_continuation() {
        use base64::Engine;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.split();
            let mut lines = BufReader::new(r).lines();
            w.write_all(b"* OK Dovecot ready.\r\n").await.unwrap();
            let line = lines.next_line().await.unwrap().unwrap();
            let tag = line.split(' ').next().unwrap().to_string();
            assert!(line.contains("AUTHENTICATE XOAUTH2"), "{line}");
            w.write_all(b"+ \r\n").await.unwrap();
            let response = lines.next_line().await.unwrap().unwrap();
            let decoded = base64::engine::general_purpose::STANDARD.decode(response).unwrap();
            assert_eq!(
                std::str::from_utf8(&decoded).unwrap(),
                "user=alice@example.com\x01auth=Bearer mailbox-token\x01\x01"
            );
            w.write_all(format!("{tag} OK Logged in\r\n").as_bytes()).await.unwrap();
        });
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut client = async_imap::Client::new(ImapStream::Plain(stream));
        read_greeting(&mut client).await.unwrap();
        let session = login(client, "alice@example.com", "mailbox-token", true).await.unwrap();
        drop(session);
        server.await.unwrap();
    }

    /// The checked address list is tried in full, not only its first answer.
    #[tokio::test]
    async fn connect_tcp_tries_all_checked_addresses() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good = listener.local_addr().unwrap();
        let closed = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap()
        };
        let target = ConnectTarget::Addrs(vec![closed, good]);
        let stream = connect_tcp(&target, good.port()).await;
        assert!(stream.is_ok(), "the second checked address is reachable");
    }

    #[test]
    fn xoauth2_aborts_on_an_error_challenge() {
        let mut auth = XOAuth2Authenticator {
            email: "alice@example.com",
            access_token: "mailbox-token",
            sent: false,
        };
        assert_eq!(auth.process(&[]), "user=alice@example.com\x01auth=Bearer mailbox-token\x01\x01");
        assert_eq!(auth.process(b"{\"status\":\"401\"}"), "");
        assert_eq!(auth.process(b"{\"status\":\"401\"}"), "");
    }
}
