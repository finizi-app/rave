//! `rav-email-server healthcheck`: asks the running server's `/api/health`
//! and exits 0 when it answers 200, 1 otherwise. For the image's HEALTHCHECK
//! and Podman Quadlet's `HealthCmd=` (an OCI image carries no HEALTHCHECK, so
//! Podman needs it in the unit), without depending on curl or a shell.
//!
//! It reads the same settings as the server (HOST, PORT, BASE_PATH) and asks
//! over loopback when the server listens on every address.

use std::time::Duration;

use crate::config::AppConfig;

/// The URL the server answers health checks on, as seen from the same host.
pub fn health_url(config: &AppConfig) -> String {
    let host = match config.host.trim() {
        "" | "0.0.0.0" => "127.0.0.1".to_string(),
        "::" | "[::]" => "[::1]".to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{h}]"),
        h => h.to_string(),
    };
    let base = config.base_path.as_deref().unwrap_or("").trim_end_matches('/');
    format!("http://{host}:{}{base}/api/health", config.port)
}

/// Exit code: 0 healthy, 1 not.
pub async fn run() -> i32 {
    let config = match AppConfig::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("healthcheck: configuration: {e}");
            return 1;
        }
    };
    check(&health_url(&config)).await
}

/// GET `url`: 0 on a 2xx answer, 1 otherwise.
pub async fn check(url: &str) -> i32 {
    let client = match reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("healthcheck: {e}");
            return 1;
        }
    };
    match client.get(url).send().await {
        Ok(r) if r.status().is_success() => 0,
        Ok(r) => {
            eprintln!("healthcheck: {url} answered {}", r.status());
            1
        }
        Err(e) => {
            eprintln!("healthcheck: {url}: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(host: &str, port: u16, base: Option<&str>) -> AppConfig {
        let mut c = AppConfig::test_defaults();
        c.host = host.into();
        c.port = port;
        c.base_path = base.map(Into::into);
        c
    }

    #[test]
    fn asks_loopback_when_listening_everywhere() {
        assert_eq!(health_url(&config("0.0.0.0", 3001, None)), "http://127.0.0.1:3001/api/health");
        assert_eq!(health_url(&config("::", 3001, None)), "http://[::1]:3001/api/health");
        assert_eq!(health_url(&config("127.0.0.1", 8080, Some("/rave"))), "http://127.0.0.1:8080/rave/api/health");
        assert_eq!(health_url(&config("fd00::5", 3001, Some("/rave/"))), "http://[fd00::5]:3001/rave/api/health");
    }

    /// One-shot HTTP server answering `status`; returns its port.
    async fn answer(status: &'static str) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await.unwrap();
            let reply = format!("HTTP/1.1 {status}\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
            s.write_all(reply.as_bytes()).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn exit_code_follows_the_answer() {
        let ok = answer("200 OK").await;
        assert_eq!(check(&health_url(&config("0.0.0.0", ok, None))).await, 0);
        let down = answer("503 Service Unavailable").await;
        assert_eq!(check(&health_url(&config("0.0.0.0", down, None))).await, 1);
        // A port nobody listens on.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(check(&health_url(&config("127.0.0.1", closed, None))).await, 1);
    }
}
