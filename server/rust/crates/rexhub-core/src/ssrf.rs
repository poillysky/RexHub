use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

fn ipv4_in_cidr(ip: Ipv4Addr, base: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0u32
    } else {
        u32::MAX << (32 - prefix)
    };
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(base)) & mask)
}

fn ipv6_in_cidr(ip: Ipv6Addr, base: [u16; 8], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0u128
    } else {
        u128::MAX << (128 - prefix)
    };
    (u128::from(ip) & mask) == (u128::from(Ipv6Addr::from(base)) & mask)
}

fn v4_private_python(ip: Ipv4Addr) -> bool {
    const PRIVATE_NETS: &[([u8; 4], u32)] = &[
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 0, 170], 31),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([240, 0, 0, 0], 4),
        ([255, 255, 255, 255], 32),
    ];
    let in_private = PRIVATE_NETS.iter().any(|(b, p)| ipv4_in_cidr(ip, *b, *p));
    let in_exception = ip == Ipv4Addr::new(192, 0, 0, 9) || ip == Ipv4Addr::new(192, 0, 0, 10);
    in_private && !in_exception
}

fn v6_private_python(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return v4_private_python(mapped);
    }
    const PRIVATE_NETS: &[([u16; 8], u32)] = &[
        ([0, 0, 0, 0, 0, 0, 0, 1], 128),               // ::1/128
        ([0, 0, 0, 0, 0, 0, 0, 0], 128),               // ::/128
        ([0, 0, 0, 0, 0, 0xffff, 0, 0], 96),           // ::ffff:0.0.0.0/96
        ([0x0064, 0xff9b, 0x0001, 0, 0, 0, 0, 0], 48), // 64:ff9b:1::/48
        ([0x0100, 0, 0, 0, 0, 0, 0, 0], 64),           // 100::/64
        ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23),           // 2001::/23
        ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32),      // 2001:db8::/32
        ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),           // 2002::/16
        ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),           // 3fff::/20
        ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),            // fc00::/7
        ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),           // fe80::/10
    ];
    const EXCEPTIONS: &[([u16; 8], u32)] = &[
        ([0x2001, 0x0001, 0, 0, 0, 0, 0, 1], 128),     // 2001:1::1
        ([0x2001, 0x0001, 0, 0, 0, 0, 0, 2], 128),     // 2001:1::2
        ([0x2001, 0x0003, 0, 0, 0, 0, 0, 0], 32),      // 2001:3::/32
        ([0x2001, 0x0004, 0x0112, 0, 0, 0, 0, 0], 48), // 2001:4:112::/48
        ([0x2001, 0x0020, 0, 0, 0, 0, 0, 0], 28),      // 2001:20::/28
        ([0x2001, 0x0030, 0, 0, 0, 0, 0, 0], 28),      // 2001:30::/28
    ];
    let in_private = PRIVATE_NETS.iter().any(|(b, p)| ipv6_in_cidr(ip, *b, *p));
    let in_exception = EXCEPTIONS.iter().any(|(b, p)| ipv6_in_cidr(ip, *b, *p));
    in_private && !in_exception
}

/// Exact alignment with Python 3.12 `ipaddress.ip_address(ip).is_global`
/// (used by `core/stream_proxy.py`).
///
/// Notes on Python 3.12 semantics:
/// - `100.64.0.0/10` (CGNAT) has `is_global == False` and `is_private == False`.
/// - `192.0.0.9/32` and `192.0.0.10/32` are exceptions inside `192.0.0.0/24` and ARE global.
/// - IPv4-mapped IPv6 uses the mapped IPv4 address's `is_global`.
/// - Python's `is_global` is `not is_private` for IPv6 (and special IPv4) and returns True
///   for multicast addresses (`224.0.0.0/4`, `ff00::/8`); `is_public_ip` preserves this exact
///   `is_global` behavior. TCP streams to multicast are not valid HTTP targets anyway.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            // is_global = self not in 100.64.0.0/10 and not self.is_private
            if ipv4_in_cidr(v4, [100, 64, 0, 0], 10) {
                return false;
            }
            !v4_private_python(v4)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(mapped));
            }
            !v6_private_python(v6)
        }
    }
}

/// Resolve `host` and verify addresses against SSRF rules.
///
/// - IP literals are checked directly (no DNS lookup).
/// - `*.localhost` hostnames are rejected unless `allow_private` is true.
/// - Domain resolution uses non-blocking `tokio::net::lookup_host`.
/// - When `allow_private == false`, ALL resolved addresses must be public (matching Python
///   `is_public_host` loop over every `getaddrinfo` result).
pub async fn resolve_public_host(
    host: &str,
    port: u16,
    allow_private: bool,
) -> Result<Vec<SocketAddr>, String> {
    let mut h = host.trim();
    if h.starts_with('[') && h.ends_with(']') && h.len() >= 2 {
        h = &h[1..h.len() - 1];
    }
    if h.is_empty() {
        return Err("主机名为空".to_string());
    }

    if let Ok(ip) = h.parse::<IpAddr>() {
        if !allow_private && !is_public_ip(ip) {
            return Err("地址非公网可达，已拒绝".to_string());
        }
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    if !allow_private {
        let lower = h.to_ascii_lowercase();
        if lower.ends_with(".localhost") {
            return Err("localhost 域名不允许".to_string());
        }
    }

    let addrs = tokio::net::lookup_host((h, port))
        .await
        .map_err(|e| format!("域名解析失败: {e}"))?;
    let mut out: Vec<SocketAddr> = Vec::new();
    for a in addrs {
        if !out.contains(&a) {
            out.push(a);
        }
    }
    if out.is_empty() {
        return Err("域名解析结果为空".to_string());
    }
    if !allow_private {
        for a in &out {
            // Strip scope id concerns — SocketAddr::ip() is plain IpAddr.
            if !is_public_ip(a.ip()) {
                return Err("解析结果包含非公网地址，已拒绝".to_string());
            }
        }
    }
    Ok(out)
}

/// Options for [`build_pinned_client_opts`].
#[derive(Clone, Copy, Debug)]
pub struct PinnedClientOptions<'a> {
    /// Total request timeout (connect + read body). `None` disables it (for long streams).
    pub total_timeout: Option<Duration>,
    pub connect_timeout: Duration,
    /// Idle read timeout between chunks. `None` disables it.
    pub read_timeout: Option<Duration>,
    /// Optional outbound proxy URL.
    pub proxy_url: Option<&'a str>,
}

/// Build a reqwest client that pins `host` to the already-validated IP addresses,
/// avoiding TOCTOU / DNS-rebinding between validation and connection while keeping
/// the original URL Host header and TLS SNI (`host` domain remains in the URL).
pub fn build_pinned_client_opts(
    host: &str,
    addrs: &[SocketAddr],
    opts: &PinnedClientOptions<'_>,
) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(opts.connect_timeout);
    if let Some(total) = opts.total_timeout {
        b = b.timeout(total);
    }
    if let Some(read) = opts.read_timeout {
        b = b.read_timeout(read);
    }
    if let Some(p) = opts.proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = reqwest::Proxy::all(p).map_err(|e| format!("proxy config failed: {e}"))?;
        b = b.proxy(proxy);
    }

    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    // For IP literals the URL itself pins the address; only domain names need DNS override.
    if h.parse::<IpAddr>().is_err() && !addrs.is_empty() {
        let override_addrs: Vec<SocketAddr> =
            addrs.iter().map(|a| SocketAddr::new(a.ip(), 0)).collect();
        b = b.resolve_to_addrs(&h.to_ascii_lowercase(), &override_addrs);
    }

    b.build().map_err(|e| e.to_string())
}

/// Build a pinned client with a total timeout (convenience wrapper).
pub fn build_pinned_client(host: &str, addrs: &[SocketAddr], timeout_secs: u64) -> reqwest::Client {
    let opts = PinnedClientOptions {
        total_timeout: Some(Duration::from_secs(timeout_secs.max(1))),
        connect_timeout: Duration::from_secs(timeout_secs.clamp(1, 30)),
        read_timeout: None,
        proxy_url: None,
    };
    match build_pinned_client_opts(host, addrs, &opts) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "build pinned client failed, using restricted fallback");
            // Never fall back to a default client that follows redirects / uses system proxy.
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(timeout_secs.clamp(1, 30)))
                .timeout(Duration::from_secs(timeout_secs.max(1)))
                .build()
                .unwrap_or_default()
        }
    }
}
