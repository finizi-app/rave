//! Guards for outbound HTTP requests to hosts named in untrusted input (WKD lookups,
//! remote images in mail): refuse anything that resolves to a non-public address so the
//! server cannot be used to reach the LAN, loopback or cloud metadata endpoints (SSRF).
//!
//! Build such clients with [`guarded_client`]: it installs the resolver and turns
//! off proxies from the environment. With `HTTPS_PROXY` set, reqwest hands the
//! host name to the proxy, the proxy resolves it and the resolver never runs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// DNS resolver that rejects any name resolving to a non-public IP, closing the
/// DNS-rebinding TOCTOU gap. The check runs inside reqwest's own connection setup -
/// the same lookup drives both validation and the socket connect, so no second
/// independent lookup can be substituted.
pub struct PrivateFilterResolver;

impl Resolve for PrivateFilterResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let hostname = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host(format!("{hostname}:0")).await?;
            let mut out: Vec<std::net::SocketAddr> = Vec::new();
            for addr in addrs {
                if is_non_public_ip(addr.ip()) {
                    return Err(format!("{hostname} resolves to non-public IP: {}", addr.ip()).into());
                }
                out.push(addr);
            }
            if out.is_empty() {
                return Err("Domain does not resolve".into());
            }
            let addrs: Addrs = Box::new(out.into_iter());
            Ok(addrs)
        })
    }
}


/// Why a mail server host failed the shared checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCheckError {
    InvalidHost,
    PortNotAllowed(u16),
    PrivateHost,
    Timeout,
    Unreachable,
}

impl std::fmt::Display for ServerCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerCheckError::InvalidHost => write!(f, "invalid server host"),
            ServerCheckError::PortNotAllowed(port) => write!(f, "port {port} is not allowed"),
            ServerCheckError::PrivateHost => write!(f, "the server is on a private network"),
            ServerCheckError::Timeout => write!(f, "the server lookup timed out"),
            ServerCheckError::Unreachable => write!(f, "the server could not be reached"),
        }
    }
}

impl std::error::Error for ServerCheckError {}

/// Validate a mail server host and port before it is used and resolve it once
/// to the addresses that may be connected to. Refuses any private, loopback
/// or link-local answer unless `allow_private` is set; `None` when private
/// hosts are allowed (the caller then connects by hostname normally).
///
/// Returns the whole address list so a dual-stack host with an unreachable
/// first address can still be reached, and so no second DNS lookup can answer
/// differently (DNS rebinding).
pub async fn check_server_addresses(
    host: &str,
    port: u16,
    allow_private: bool,
    allowed_ports: &[u16],
) -> Result<Option<Vec<std::net::SocketAddr>>, ServerCheckError> {
    if !allowed_ports.contains(&port) {
        return Err(ServerCheckError::PortNotAllowed(port));
    }
    let host = host.trim();
    if host.is_empty()
        || host.len() > 253
        || host.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | '?' | '#' | ':' | '[' | ']'))
    {
        return Err(ServerCheckError::InvalidHost);
    }
    if allow_private {
        return Ok(None);
    }
    let addrs = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| ServerCheckError::Timeout)?
    .map_err(|_| ServerCheckError::Unreachable)?;
    let addrs: Vec<std::net::SocketAddr> = addrs.collect();
    if addrs.is_empty() {
        return Err(ServerCheckError::Unreachable);
    }
    if addrs.iter().any(|a| is_non_public_ip(a.ip())) {
        return Err(ServerCheckError::PrivateHost);
    }
    Ok(Some(addrs))
}

/// A reqwest client builder for requests to hosts named in untrusted input:
/// names resolve through [`PrivateFilterResolver`], and `HTTP(S)_PROXY` /
/// `ALL_PROXY` from the environment are ignored so a proxy cannot resolve them
/// instead. IP literals never reach a resolver; callers still refuse them.
pub fn guarded_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().no_proxy().dns_resolver(Arc::new(PrivateFilterResolver))
}

/// Cloud metadata and host-agent endpoints that are not covered by the private
/// ranges below (or are, but must stay refused even if a private range is ever
/// allowed): Azure's wire server (a public-range address), Oracle Cloud,
/// Alibaba Cloud, and the AWS IPv6 instance metadata service. The common
/// 169.254.169.254 is link-local and refused with that range.
const METADATA_V4: [Ipv4Addr; 4] = [
    Ipv4Addr::new(168, 63, 129, 16),
    Ipv4Addr::new(192, 0, 0, 192),
    Ipv4Addr::new(100, 100, 100, 200),
    Ipv4Addr::new(169, 254, 169, 254),
];
const METADATA_V6: [Ipv6Addr; 1] = [Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)];

/// Whether this is a cloud metadata or host-agent address.
pub fn is_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => METADATA_V4.contains(&v4),
        IpAddr::V6(v6) => METADATA_V6.contains(&v6) || embedded_v4(v6).is_some_and(|v4| METADATA_V4.contains(&v4)),
    }
}

fn is_non_public_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        // Carrier-grade NAT 100.64.0.0/10 (also used by Tailscale and similar overlays)
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // "This network" 0.0.0.0/8
        || o[0] == 0
        // IETF protocol assignments 192.0.0.0/24
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        // Benchmarking 198.18.0.0/15
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        // Reserved 240.0.0.0/4 (with broadcast)
        || o[0] >= 240
}

/// The IPv4 address an IPv6 address carries, when it is one of the forms
/// that reach an IPv4 host: IPv4-mapped `::ffff:a.b.c.d`, IPv4-compatible
/// `::a.b.c.d`, NAT64 `64:ff9b::a.b.c.d` and 6to4 `2002:aabb:ccdd::`.
fn embedded_v4(v6: std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    let s = v6.segments();
    let low = |hi: u16, lo: u16| std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    // ::a.b.c.d (not :: and ::1, which are checked as IPv6)
    if s[..6] == [0; 6] && (s[6] != 0 || s[7] > 1) {
        return Some(low(s[6], s[7]));
    }
    // NAT64 well-known prefix 64:ff9b::/96
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return Some(low(s[6], s[7]));
    }
    // 6to4 2002::/16
    if s[0] == 0x2002 {
        return Some(low(s[1], s[2]));
    }
    None
}

/// Returns true for IPs that must never be the target of an outbound request.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    if is_metadata_ip(ip) {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => is_non_public_v4(v4),
        IpAddr::V6(v6) => {
            // Addresses that carry an IPv4 address are classified by it.
            if let Some(v4) = embedded_v4(v6) {
                return is_non_public_v4(v4);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfec0 // site-local fec0::/10 (deprecated)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{guarded_client, is_metadata_ip, is_non_public_ip};

    #[tokio::test]
    async fn server_addresses_are_checked_and_all_returned() {
        use super::{check_server_addresses, ServerCheckError};
        assert_eq!(
            check_server_addresses("127.0.0.1", 587, false, &[587]).await.unwrap_err(),
            ServerCheckError::PrivateHost
        );
        assert!(check_server_addresses("127.0.0.1", 587, true, &[587]).await.unwrap().is_none());
        assert_eq!(
            check_server_addresses("localhost", 25, true, &[587]).await.unwrap_err(),
            ServerCheckError::PortNotAllowed(25)
        );
        assert_eq!(
            check_server_addresses("bad host", 587, true, &[587]).await.unwrap_err(),
            ServerCheckError::InvalidHost
        );
        assert!(check_server_addresses("8.8.8.8", 587, false, &[587]).await.unwrap().unwrap().iter().any(|a| a.ip().to_string() == "8.8.8.8"));
    }

    #[test]
    fn cloud_metadata_addresses_are_refused() {
        for ip in [
            "168.63.129.16",       // Azure wire server, in a public range
            "192.0.0.192",         // Oracle Cloud
            "100.100.100.200",     // Alibaba Cloud
            "169.254.169.254",     // AWS, GCP, Azure IMDS, ...
            "fd00:ec2::254",       // AWS IMDS over IPv6
            "::ffff:168.63.129.16",
            "64:ff9b::a83f:8110",  // NAT64 of 168.63.129.16
        ] {
            let ip = ip.parse().unwrap();
            assert!(is_metadata_ip(ip), "{ip} is a metadata address");
            assert!(is_non_public_ip(ip), "{ip} should be non-public");
        }
        // Its neighbours are ordinary public addresses.
        for ip in ["168.63.129.15", "168.63.129.17"] {
            assert!(!is_non_public_ip(ip.parse().unwrap()), "{ip} should be public");
        }
    }

    /// Run in a child process (the proxy variables are process-wide): with
    /// `HTTP_PROXY` and `ALL_PROXY` pointing at a listener, a guarded client
    /// still resolves the name itself and refuses it; the listener never sees a
    /// connection.
    #[test]
    fn proxy_variables_do_not_bypass_the_guard() {
        if std::env::var_os("RAV_NET_GUARD_PROXY_CHILD").is_some() {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let err = rt
                .block_on(async {
                    let client = guarded_client().timeout(std::time::Duration::from_secs(3)).build().unwrap();
                    client.get("http://localhost:9/").send().await
                })
                .expect_err("localhost must be refused");
            let chain = format!("{err:?}");
            assert!(chain.contains("non-public"), "refused by the resolver, not the proxy: {chain}");
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "net_guard::tests::proxy_variables_do_not_bypass_the_guard", "--nocapture"])
            .env("RAV_NET_GUARD_PROXY_CHILD", "1")
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        assert!(out.status.success(), "child failed: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "child ran the test");
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock), "nothing went through the proxy");
    }

    #[test]
    fn classifies_addresses() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.10", "169.254.169.254", "100.64.1.1", "::1", "fd00::1", "fe80::1", "::ffff:127.0.0.1", "0.0.0.0"] {
            assert!(is_non_public_ip(ip.parse().unwrap()), "{ip} should be non-public");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111", "100.128.0.1"] {
            assert!(!is_non_public_ip(ip.parse().unwrap()), "{ip} should be public");
        }
    }

    #[test]
    fn classifies_reserved_ranges_and_embedded_ipv4() {
        for ip in [
            "0.1.2.3",           // 0.0.0.0/8
            "192.0.0.8",         // 192.0.0.0/24
            "198.18.0.1",        // 198.18.0.0/15
            "198.19.255.255",
            "240.0.0.1",         // 240.0.0.0/4
            "255.255.255.255",
            "64:ff9b::7f00:1",   // NAT64 → 127.0.0.1
            "64:ff9b::a00:1",    // NAT64 → 10.0.0.1
            "::7f00:1",          // IPv4-compatible 127.0.0.1
            "::a9fe:a9fe",       // IPv4-compatible 169.254.169.254
            "2002:7f00:1::",     // 6to4 of 127.0.0.1
            "2002:c0a8:101::1",  // 6to4 of 192.168.1.1
            "fec0::1",           // site-local
        ] {
            assert!(is_non_public_ip(ip.parse().unwrap()), "{ip} should be non-public");
        }
        for ip in ["64:ff9b::808:808", "2002:808:808::1", "198.20.0.1", "192.0.1.1", "::808:808"] {
            assert!(!is_non_public_ip(ip.parse().unwrap()), "{ip} should be public");
        }
    }
}
