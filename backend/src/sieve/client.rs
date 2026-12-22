//! Minimal ManageSieve client (RFC 5804): list, read and write scripts.
//!
//! Uses STARTTLS when the server offers it (the password crosses the network in the
//! AUTHENTICATE command), trusting the system roots plus TLS_CA_CERT_PATH like IMAP.

use base64::Engine;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{Duration, timeout};

/// Where and how to reach the ManageSieve server.
#[derive(Clone, Debug)]
pub struct SieveTarget {
    pub host: String,
    pub port: u16,
    /// Extra CA certificate (PEM) to trust, e.g. a self-signed mail server cert.
    pub ca_cert_path: Option<String>,
    /// Refuse to log in without STARTTLS (TLS_ENABLED); a loopback host is exempt.
    pub require_tls: bool,
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

pub struct SieveConn {
    stream: BufReader<Box<dyn Io>>,
}

/// One server response: OK/NO/BYE, its text, and any literals/quoted lines before it.
struct Reply {
    ok: bool,
    text: String,
    data: Vec<String>,
}

const IO_TIMEOUT: Duration = Duration::from_secs(15);

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl SieveConn {
    /// Connect, STARTTLS when offered, and log in.
    pub async fn connect(target: &SieveTarget, email: &str, password: &str) -> Result<Self, String> {
        timeout(IO_TIMEOUT, Self::connect_inner(target, email, password))
            .await
            .map_err(|_| "ManageSieve: connection timed out".to_string())?
    }

    async fn connect_inner(target: &SieveTarget, email: &str, password: &str) -> Result<Self, String> {
        let tcp = TcpStream::connect((target.host.as_str(), target.port))
            .await
            .map_err(|e| format!("ManageSieve: connect failed: {e}"))?;
        let mut conn = SieveConn { stream: BufReader::new(Box::new(tcp)) };

        let greeting = conn.read_reply().await?;
        let offers_tls = greeting.data.iter().any(|l| l.eq_ignore_ascii_case("\"STARTTLS\""));
        // Without TLS the login (AUTHENTICATE PLAIN) would cross the network in
        // clear text, e.g. when an attacker strips STARTTLS from the greeting.
        if !offers_tls && target.require_tls && !is_loopback(&target.host) {
            return Err("ManageSieve: the server does not offer STARTTLS; not sending the password in clear text".to_string());
        }
        if offers_tls {
            conn.send("STARTTLS\r\n").await?;
            let r = conn.read_reply().await?;
            if !r.ok {
                return Err(format!("ManageSieve: STARTTLS refused: {}", r.text));
            }
            let tcp = conn.stream.into_inner();
            let mut builder = native_tls::TlsConnector::builder();
            if let Some(path) = &target.ca_cert_path
                && let Ok(pem) = std::fs::read(path)
                && let Ok(ca) = crate::extra_ca::ExtraCa::from_pem(&pem)
            {
                ca.add_to(&mut builder);
            }
            let connector: async_native_tls::TlsConnector = builder.into();
            let tls = connector
                .connect(&target.host, tcp)
                .await
                .map_err(|e| format!("ManageSieve: TLS handshake failed: {e}"))?;
            conn = SieveConn { stream: BufReader::new(Box::new(tls)) };
            // The server re-sends its capabilities after STARTTLS.
            conn.read_reply().await?;
        }

        // An SSO session stores a sealed identity marker in the password slot.
        // Exchange it for a short-lived Rave mailbox token and use XOAUTH2, the
        // same token Dovecot accepts for IMAP/SMTP, so ManageSieve works too.
        let endpoint = crate::auth::oidc::MailEndpoint::Sieve { host: &target.host, port: target.port };
        let oauth_token = match crate::auth::oidc::mail_oauth_token(password, email, endpoint).await {
            Ok(token) => token,
            Err(e) => return Err(format!("ManageSieve: SSO mailbox token request failed: {e}")),
        };
        let auth_command = auth_command_for(email, password, oauth_token);
        conn.send(&format!("{auth_command}\r\n")).await?;
        let r = conn.read_reply().await?;
        if !r.ok {
            return Err(format!("ManageSieve: login failed: {}", r.text));
        }
        Ok(conn)
    }

    /// `(name, active)` for every script.
    pub async fn list_scripts(&mut self) -> Result<Vec<(String, bool)>, String> {
        self.send("LISTSCRIPTS\r\n").await?;
        let r = self.ok_reply().await?;
        Ok(r.data
            .iter()
            .filter_map(|line| {
                let (name, rest) = parse_quoted(line)?;
                Some((name, rest.trim().eq_ignore_ascii_case("ACTIVE")))
            })
            .collect())
    }

    pub async fn get_script(&mut self, name: &str) -> Result<String, String> {
        self.send(&format!("GETSCRIPT {}\r\n", quote(name))).await?;
        let r = self.ok_reply().await?;
        Ok(r.data.into_iter().next().unwrap_or_default())
    }

    /// Store a script. The server checks it first; its error text is returned on failure.
    pub async fn put_script(&mut self, name: &str, script: &str) -> Result<(), String> {
        let bytes = script.as_bytes();
        self.send(&format!("PUTSCRIPT {} {{{}+}}\r\n", quote(name), bytes.len())).await?;
        self.stream.get_mut().write_all(bytes).await.map_err(io_err)?;
        self.send("\r\n").await?;
        self.ok_reply().await.map(|_| ())
    }

    pub async fn set_active(&mut self, name: &str) -> Result<(), String> {
        self.send(&format!("SETACTIVE {}\r\n", quote(name))).await?;
        self.ok_reply().await.map(|_| ())
    }

    pub async fn logout(mut self) {
        let _ = self.send("LOGOUT\r\n").await;
    }

    async fn send(&mut self, s: &str) -> Result<(), String> {
        let w = self.stream.get_mut();
        timeout(IO_TIMEOUT, async {
            w.write_all(s.as_bytes()).await?;
            w.flush().await
        })
        .await
        .map_err(|_| "ManageSieve: write timed out".to_string())?
        .map_err(io_err)
    }

    async fn ok_reply(&mut self) -> Result<Reply, String> {
        let r = self.read_reply().await?;
        if r.ok { Ok(r) } else { Err(r.text) }
    }

    /// Read lines (and `{n}` literals) up to the final OK/NO/BYE line.
    async fn read_reply(&mut self) -> Result<Reply, String> {
        let mut data = Vec::new();
        loop {
            let line = self.read_line().await?;
            let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
            if let Some(n) = literal_len(&trimmed) {
                data.push(self.read_literal(n).await?);
                continue;
            }
            let upper = trimmed.to_ascii_uppercase();
            for (word, ok) in [("OK", true), ("NO", false), ("BYE", false)] {
                if upper == word || upper.starts_with(&format!("{word} ")) {
                    let mut text = trimmed[word.len()..].trim().to_string();
                    // Human-readable text may come as a literal at the end of the line.
                    if let Some(n) = text.rsplit(' ').next().and_then(literal_len) {
                        text = self.read_literal(n).await?;
                        let _ = self.read_line().await;
                    }
                    return Ok(Reply { ok, text: unquote(&text), data });
                }
            }
            data.push(trimmed);
        }
    }

    async fn read_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        let n = timeout(IO_TIMEOUT, self.stream.read_line(&mut line))
            .await
            .map_err(|_| "ManageSieve: read timed out".to_string())?
            .map_err(io_err)?;
        if n == 0 {
            return Err("ManageSieve: connection closed".to_string());
        }
        Ok(line)
    }

    async fn read_literal(&mut self, n: usize) -> Result<String, String> {
        let mut buf = vec![0u8; n];
        timeout(IO_TIMEOUT, self.stream.read_exact(&mut buf))
            .await
            .map_err(|_| "ManageSieve: read timed out".to_string())?
            .map_err(io_err)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

fn plain_auth_command(email: &str, password: &str) -> String {
    let mut creds = vec![0u8];
    creds.extend_from_slice(email.as_bytes());
    creds.push(0);
    creds.extend_from_slice(password.as_bytes());
    let encoded = base64::engine::general_purpose::STANDARD.encode(&creds);
    format!("AUTHENTICATE \"PLAIN\" \"{encoded}\"")
}

fn auth_command_for(email: &str, password: &str, oauth_token: Option<String>) -> String {
    match oauth_token {
        Some(token) => xoauth2_auth_command(email, &token),
        None => plain_auth_command(email, password),
    }
}

fn xoauth2_auth_command(email: &str, token: &str) -> String {
    let creds = format!("user={email}\x01auth=Bearer {token}\x01\x01");
    let encoded = base64::engine::general_purpose::STANDARD.encode(creds);
    format!("AUTHENTICATE \"XOAUTH2\" \"{encoded}\"")
}

fn io_err(e: std::io::Error) -> String {
    format!("ManageSieve: {e}")
}

/// `{123}` or `{123+}` (a whole line or the last word of one).
fn literal_len(s: &str) -> Option<usize> {
    let inner = s.trim().strip_prefix('{')?.strip_suffix('}')?;
    inner.trim_end_matches('+').parse().ok()
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn unquote(s: &str) -> String {
    match parse_quoted(s) {
        Some((v, rest)) if rest.trim().is_empty() => v,
        _ => s.to_string(),
    }
}

/// A leading quoted string and the text after it.
fn parse_quoted(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let body = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                if let Some((_, n)) = chars.next() {
                    out.push(n);
                }
            }
            '"' => return Some((out, &body[i + 1..])),
            _ => out.push(c),
        }
    }
    None
}

/// Upload a script and make it active (the original local-filter push).
pub async fn push_script(target: &SieveTarget, email: &str, password: &str, script_name: &str, script: &str) -> Result<(), String> {
    let mut conn = SieveConn::connect(target, email, password).await?;
    conn.put_script(script_name, script).await?;
    conn.set_active(script_name).await?;
    conn.logout().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managesieve_uses_xoauth2_when_an_sso_mailbox_token_is_available() {
        let cmd = auth_command_for("alice@example.com", "unused", Some("token".into()));
        assert!(cmd.starts_with("AUTHENTICATE \"XOAUTH2\""), "{cmd}");
        let plain = auth_command_for("alice@example.com", "secret", None);
        assert!(plain.starts_with("AUTHENTICATE \"PLAIN\""), "{plain}");
    }

    #[test]
    fn xoauth2_auth_command_uses_the_sasl_initial_response() {
        let cmd = xoauth2_auth_command("alice@example.com", "token");
        let encoded = cmd.split('"').nth(3).unwrap();
        let decoded = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(encoded).unwrap()).unwrap();
        assert_eq!(decoded, "user=alice@example.com\u{1}auth=Bearer token\u{1}\u{1}");
    }

    #[test]
    fn parses_protocol_bits() {
        assert_eq!(literal_len("{42}"), Some(42));
        assert_eq!(literal_len("{7+}"), Some(7));
        assert_eq!(literal_len("\"x\""), None);
        assert_eq!(parse_quoted("\"rules\" ACTIVE"), Some(("rules".to_string(), " ACTIVE")));
        assert_eq!(parse_quoted(r#""a \"b\"" x"#), Some(("a \"b\"".to_string(), " x")));
        assert_eq!(quote("a\"b"), r#""a\"b""#);
        assert_eq!(unquote("\"line 3: error\""), "line 3: error");
    }
}
