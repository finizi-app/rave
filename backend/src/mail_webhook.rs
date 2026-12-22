//! Generic mail-event webhook.
//!
//! When `MAIL_WEBHOOK_URL` and `MAIL_WEBHOOK_SECRET` are set, new mail that
//! reaches a user's mailbox (fetched from a connected account, delivered by
//! LMTP, or stored by an IMAP client) produces one signed event:
//!
//! ```json
//! {"event":"message.received","id":"...","sent_at":"2026-12-10T08:00:00Z",
//!  "login":"anna@example.com","folder":"INBOX","uid":42,
//!  "message_id":"<...>","subject":"...","from_name":"...",
//!  "from_address":"...","date_epoch":1796890000,"size":1234,
//!  "has_attachments":true}
//! ```
//!
//! Headers: `X-Rave-Event: message.received` and
//! `X-Rave-Signature: sha256=<hex HMAC-SHA256 of the raw body>`. Delivery is
//! best effort: three attempts with backoff, no persistent queue.

use std::sync::OnceLock;
use std::time::Duration;

use hmac::{KeyInit, Mac, SimpleHmac};
use serde::Serialize;
use sha2::Sha256;

use crate::config::AppConfig;
use crate::imap::types::ImapMessageHeader;

type HmacSha256 = SimpleHmac<Sha256>;

static GLOBAL: OnceLock<std::sync::Arc<MailWebhook>> = OnceLock::new();

pub fn init(config: &AppConfig) -> Option<std::sync::Arc<MailWebhook>> {
    let (Some(url), Some(secret)) = (config.mail_webhook_url.clone(), config.mail_webhook_secret.clone()) else {
        return None;
    };
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().ok()?;
    let webhook = std::sync::Arc::new(MailWebhook {
        url,
        secret: secret.into_bytes(),
        client,
    });
    let _ = GLOBAL.set(webhook.clone());
    Some(webhook)
}

pub fn global() -> Option<&'static std::sync::Arc<MailWebhook>> {
    GLOBAL.get()
}

pub struct MailWebhook {
    url: String,
    secret: Vec<u8>,
    client: reqwest::Client,
}

#[derive(Debug, Clone, Serialize)]
pub struct MailEvent {
    pub event: &'static str,
    pub id: String,
    pub sent_at: String,
    pub login: String,
    pub folder: String,
    pub uid: u32,
    pub message_id: Option<String>,
    pub subject: String,
    pub from_name: String,
    pub from_address: String,
    pub date_epoch: i64,
    pub size: u32,
    pub has_attachments: bool,
}

impl MailEvent {
    pub fn for_header(login: &str, folder: &str, header: &ImapMessageHeader) -> Self {
        let mut id = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rng(), &mut id);
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let from = header.from.first();
        Self {
            event: "message.received",
            id,
            sent_at: chrono::Utc::now().to_rfc3339(),
            login: login.to_string(),
            folder: folder.to_string(),
            uid: header.uid,
            message_id: header.message_id.clone(),
            subject: header.subject.clone().unwrap_or_default(),
            from_name: from.and_then(|a| a.name.clone()).unwrap_or_default(),
            from_address: from.map(|a| a.address.clone()).unwrap_or_default(),
            date_epoch: header.date_epoch,
            size: header.size,
            has_attachments: header.has_attachments,
        }
    }
}

impl MailWebhook {
    pub fn notify(&self, event: MailEvent) {
        let Ok(body) = serde_json::to_vec(&event) else {
            return;
        };
        let signature = self.sign(&body);
        let (url, client) = (self.url.clone(), self.client.clone());
        tokio::spawn(async move {
            for attempt in 0..3 {
                let response = client
                    .post(&url)
                    .header("content-type", "application/json")
                    .header("x-rave-event", "message.received")
                    .header("x-rave-signature", format!("sha256={signature}"))
                    .header("user-agent", "rave-webhook/1")
                    .body(body.clone())
                    .send()
                    .await;
                match response {
                    Ok(response) if response.status().is_success() => return,
                    Ok(response) => {
                        tracing::warn!(status = %response.status(), attempt, "Mail webhook refused the event");
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, attempt, "Mail webhook delivery failed");
                    }
                }
                tokio::time::sleep(Duration::from_millis(500 * (attempt + 1) as u64)).await;
            }
        });
    }

    fn sign(&self, body: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        mac.update(body);
        mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> ImapMessageHeader {
        ImapMessageHeader {
            uid: 7,
            subject: Some("Invoice".into()),
            from: vec![crate::imap::types::EmailAddress {
                name: Some("Vendor".into()),
                address: "vendor@example.com".into(),
            }],
            to: Vec::new(),
            date: None,
            date_epoch: 1_796_890_000,
            flags: Vec::new(),
            has_attachments: true,
            size: 987,
            message_id: Some("<m@example.com>".into()),
            in_reply_to: None,
            references: None,
            cc: Vec::new(),
            delivered_to: Vec::new(),
            fetched_from: None,
            reaction: None,
            arrived: None,
        }
    }

    #[test]
    fn event_carries_the_mail_fields_and_signature_is_stable() {
        let event = MailEvent::for_header("anna@example.com", "INBOX", &header());
        let body = serde_json::to_vec(&event).unwrap();
        let webhook = MailWebhook {
            url: "http://127.0.0.1:9/hook".into(),
            secret: b"secret".to_vec(),
            client: reqwest::Client::new(),
        };
        let first = webhook.sign(&body);
        let second = webhook.sign(&body);
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert_eq!(event.login, "anna@example.com");
        assert_eq!(event.uid, 7);
        assert_eq!(event.message_id.as_deref(), Some("<m@example.com>"));
    }
}
