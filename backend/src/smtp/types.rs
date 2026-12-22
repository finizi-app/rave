//! SMTP data types.

use serde::{Deserialize, Serialize};

/// Parameters needed to establish an SMTP connection.
/// Passed explicitly to every trait method so the trait stays stateless.
#[derive(Clone)]
pub struct SmtpCredentials {
    /// TLS SNI hostname, also used in Message-ID generation.
    pub host: String,
    /// TCP connect address. May differ from host to avoid hairpin NAT.
    /// When equal to host, behaves identically to the original single-host design.
    pub connect_host: String,
    /// All checked addresses to try (first is `connect_host`); empty means just
    /// `connect_host`. Set when a custom server was resolved and pinned.
    pub connect_hosts: Vec<String>,
    pub port: u16,
    pub tls: bool,
    pub email: String,
    pub password: String,
    /// Pre-built TLS parameters from MailTransport. Includes any custom CA cert.
    /// None falls back to lettre's default relay builders (system roots).
    pub tls_params: Option<lettre::transport::smtp::client::TlsParameters>,
    /// STARTTLS (true) or implicit TLS (false); `None`: by port (587 is STARTTLS).
    pub starttls: Option<bool>,
    /// Log in with SASL XOAUTH2 (`password` holds the OAuth access token).
    pub xoauth2: bool,
}

// Manual Debug impl: TlsParameters doesn't implement Debug, and we omit password.
impl std::fmt::Debug for SmtpCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpCredentials")
            .field("host", &self.host)
            .field("connect_host", &self.connect_host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("starttls", &self.starttls)
            .field("xoauth2", &self.xoauth2)
            .field("email", &self.email)
            .field("tls_params", &self.tls_params.as_ref().map(|_| "TlsParameters(..)"))
            .finish()
    }
}

/// Whether to sign or sign+encrypt an outbound PGP/MIME message.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PgpMode {
    Sign,
    Encrypt,
}

/// Parameters for PGP/MIME message wrapping.
/// Set by the client after performing crypto in the browser worker.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PgpSendParams {
    pub mode: PgpMode,
    /// Armored detached signature (for Sign mode).
    pub signature: Option<String>,
    /// Armored PGP MESSAGE ciphertext (for Encrypt mode).
    pub ciphertext: Option<String>,
    /// micalg value for multipart/signed (e.g. "pgp-sha256").
    pub micalg: String,
    /// Sign mode: the first MIME part exactly as the client signed it
    /// (RFC 3156), sent as it is. None from clients before it (and queued
    /// sends from then): the part is rebuilt from the text body.
    #[serde(default)]
    pub signed_part: Option<String>,
    /// Inline PGP instead of PGP/MIME: the message goes as plain text whose
    /// text is the armored message (encrypt, `ciphertext`) or the
    /// cleartext-signed text (sign, `signature`), with `files` as its
    /// attachments (each encrypted as `name.pgp`, or the files and a
    /// detached `name.sig` for each). See `routes::send::inline_pgp_parts`.
    #[serde(default)]
    pub inline: bool,
    /// Inline PGP: the attachments, as the client made them.
    #[serde(default)]
    pub files: Vec<PgpInlineFile>,
}

/// An attachment of an inline-PGP message, made in the browser: a file
/// encrypted on its own, or a file and its detached signature.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct PgpInlineFile {
    pub filename: String,
    pub content_type: String,
    /// The bytes, base64.
    pub data: String,
}

/// A message ready to be sent via SMTP.
#[derive(Debug, Clone)]
pub struct SendableMessage {
    /// Sender email address.
    pub from: String,
    /// Primary recipients.
    pub to: Vec<String>,
    /// CC recipients.
    pub cc: Vec<String>,
    /// BCC recipients.
    pub bcc: Vec<String>,
    /// Subject line.
    pub subject: String,
    /// Plain-text body.
    pub text_body: String,
    /// Optional HTML body.
    pub html_body: Option<String>,
    /// In-Reply-To header value for threading.
    pub in_reply_to: Option<String>,
    /// Reply-To address (the sending identity's, Settings → Accounts).
    pub reply_to: Option<String>,
    /// References header value for threading.
    pub references: Option<String>,
    /// File attachments.
    pub attachments: Vec<AttachmentData>,
    /// When true, adds `Auto-Submitted: auto-replied` per RFC 3834.
    /// Set on automated replies (vacation responder) to prevent mail loops.
    pub auto_submitted: bool,
    /// Sent by a filter's "forward" action: adds [`FILTER_FORWARD_HEADER`],
    /// which filters check so they never forward a forward again.
    pub filter_forward: bool,
    /// If set, wrap outbound message in PGP/MIME.
    pub pgp: Option<PgpSendParams>,
    /// iCalendar object sent as a `text/calendar` part (iMIP), e.g. a
    /// `METHOD:REPLY` answering a meeting invitation.
    pub calendar: Option<String>,
}

/// A single file attachment to include in an outgoing message.
#[derive(Debug, Clone)]
pub struct AttachmentData {
    /// Filename as it should appear to the recipient.
    pub filename: String,
    /// MIME content type (e.g. "application/pdf").
    pub content_type: String,
    /// Raw file content.
    pub data: Vec<u8>,
    /// Optional Content-ID for inline images (referenced via `cid:` in HTML).
    /// When set, the attachment is treated as an inline image rather than a
    /// regular file attachment.
    pub content_id: Option<String>,
}

/// Header on messages a filter forwarded (value `yes`); a message that has it
/// is never forwarded by a filter again (mail loops).
pub const FILTER_FORWARD_HEADER: &str = "X-Rave-Forwarded";

