use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Url;

pub const DEFAULT_HTTP_TIMEOUT_MS: u64 = 30_000;
pub const MAX_HTTP_TIMEOUT_MS: u64 = 600_000;
pub const DEFAULT_HTTP_MAX_RESPONSE_BYTES: usize = 1_000_000;
pub const MAX_HTTP_MAX_RESPONSE_BYTES: usize = 64 * 1_048_576;
pub const DEFAULT_HTTP_MAX_REDIRECTS: usize = 5;
pub const MAX_HTTP_MAX_REDIRECTS: usize = 20;
pub const MAX_PINNED_IPS: usize = 8;

#[derive(Debug, Clone, thiserror::Error)]
pub enum OutboundHttpError {
    #[error("{0}")]
    TargetBlocked(String),
    #[error("{0}")]
    DnsFailure(String),
    #[error("HTTP request timed out after {0}ms")]
    Timeout(u64),
    #[error("HTTP redirect limit exceeded; last hop {from} -> {to}")]
    RedirectLimitExceeded { from: String, to: String },
    #[error("HTTP response exceeds maxResponseBytes after {actual} bytes (cap {cap})")]
    ResponseTooLarge { actual: usize, cap: usize },
    #[error("{0}")]
    InvalidOptions(String),
    #[error("{0}")]
    Transport(String),
}

impl OutboundHttpError {
    /// Mirrors Go's `executors.IsTargetBlocked(err)`: URL-policy and SSRF
    /// rejections return `true`; DNS failures and transport errors return `false`.
    pub fn is_target_blocked(&self) -> bool {
        matches!(self, Self::TargetBlocked(_))
    }
}

pub fn normalize_hostname(hostname: &str) -> String {
    let lower = hostname.to_ascii_lowercase();
    let trimmed = lower
        .strip_prefix('[')
        .unwrap_or(&lower)
        .strip_suffix(']')
        .unwrap_or(&lower);
    trimmed.trim_end_matches('.').to_owned()
}

pub fn is_private_hostname(hostname: &str) -> bool {
    let norm = normalize_hostname(hostname);
    if norm == "localhost" || norm == "localhost.localdomain" || norm.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = norm.parse::<IpAddr>() {
        return is_private_ip(ip);
    }
    false
}

/// Reports whether `ip` falls into any blocked private, loopback, CGNAT,
/// link-local/metadata, documentation, multicast, transition, or reserved CIDR
/// class (matching Go's `executors.IsPrivateIP` verbatim, including IPv4-mapped IPv6).
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    // 0.0.0.0/8
    a == 0
        // 10.0.0.0/8
        || a == 10
        // 100.64.0.0/10 (CGNAT)
        || (a == 100 && (64..=127).contains(&b))
        // 127.0.0.0/8 (loopback)
        || a == 127
        // 169.254.0.0/16 (link-local / cloud metadata)
        || (a == 169 && b == 254)
        // 172.16.0.0/12
        || (a == 172 && (16..=31).contains(&b))
        // 192.0.0.0/24
        || (a == 192 && b == 0 && c == 0)
        // 192.0.2.0/24 (TEST-NET-1)
        || (a == 192 && b == 0 && c == 2)
        // 192.88.99.0/24 (6to4 relay)
        || (a == 192 && b == 88 && c == 99)
        // 192.168.0.0/16
        || (a == 192 && b == 168)
        // 198.18.0.0/15 (benchmark)
        || (a == 198 && (18..=19).contains(&b))
        // 198.51.100.0/24 (TEST-NET-2)
        || (a == 198 && b == 51 && c == 100)
        // 203.0.113.0/24 (TEST-NET-3)
        || (a == 203 && b == 0 && c == 113)
        // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved/broadcast)
        || a >= 224
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    // ::/96 (deprecated IPv4-compatible, ::, ::1)
    (seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0)
        // ::ffff:0:0:0/96 (SIIT / IPv4-translated)
        || (seg[0] == 0
            && seg[1] == 0
            && seg[2] == 0
            && seg[3] == 0
            && seg[4] == 0xffff
            && seg[5] == 0)
        // 64:ff9b::/96 (NAT64 well-known)
        || (seg[0] == 0x0064
            && seg[1] == 0xff9b
            && seg[2] == 0
            && seg[3] == 0
            && seg[4] == 0
            && seg[5] == 0)
        // 64:ff9b:1::/48 (NAT64 local-use)
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        // 100::/64 (discard-only)
        || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0)
        // 2001::/32 (Teredo)
        || (seg[0] == 0x2001 && seg[1] == 0)
        // 2001:2::/48 (benchmark)
        || (seg[0] == 0x2001 && seg[1] == 0x0002 && seg[2] == 0)
        // 2001:10::/28 (ORCHID) and 2001:20::/28 (ORCHIDv2)
        || (seg[0] == 0x2001 && ((seg[1] & 0xfff0) == 0x0010 || (seg[1] & 0xfff0) == 0x0020))
        // 2001:db8::/32 (documentation)
        || (seg[0] == 0x2001 && seg[1] == 0x0db8)
        // 2002::/16 (6to4)
        || seg[0] == 0x2002
        // 3fff::/20 (documentation)
        || (seg[0] == 0x3fff && (seg[1] & 0xf000) == 0)
        // fc00::/7 (ULA)
        || (seg[0] & 0xfe00) == 0xfc00
        // fe80::/10 (link-local)
        || (seg[0] & 0xffc0) == 0xfe80
        // fec0::/10 (site-local)
        || (seg[0] & 0xffc0) == 0xfec0
        // ff00::/8 (multicast)
        || (seg[0] & 0xff00) == 0xff00
}

pub fn same_origin(a: &Url, b: &Url) -> bool {
    if !a.scheme().eq_ignore_ascii_case(b.scheme()) {
        return false;
    }
    let host_a = a.host_str().map(normalize_hostname);
    let host_b = b.host_str().map(normalize_hostname);
    if host_a != host_b || host_a.is_none() {
        return false;
    }
    a.port_or_known_default() == b.port_or_known_default()
}

/// Returns true when `host` matches at least one pattern in `allowed_hosts`
/// (or when `allowed_hosts` is empty). `*.suffix` matches subdomains only.
pub fn host_allowed(host: &str, allowed_hosts: &[String]) -> bool {
    if allowed_hosts.is_empty() {
        return true;
    }
    let norm_host = normalize_hostname(host);
    if norm_host.is_empty() {
        return false;
    }
    allowed_hosts.iter().any(|raw| {
        let pattern = normalize_hostname(raw.trim());
        if pattern.is_empty() {
            return false;
        }
        if let Some(suffix) = pattern.strip_prefix("*.") {
            !suffix.is_empty()
                && norm_host.len() > suffix.len() + 1
                && norm_host.ends_with(suffix)
                && norm_host.as_bytes()[norm_host.len() - suffix.len() - 1] == b'.'
        } else {
            norm_host == pattern
        }
    })
}

pub fn validate_target_url(raw_url: &str) -> Result<Url, OutboundHttpError> {
    if raw_url.trim().is_empty() {
        return Err(OutboundHttpError::TargetBlocked(
            "HTTP target url is required".to_owned(),
        ));
    }
    let target = Url::parse(raw_url)
        .map_err(|e| OutboundHttpError::TargetBlocked(format!("invalid url: {e}")))?;
    if target.scheme() != "http" && target.scheme() != "https" {
        return Err(OutboundHttpError::TargetBlocked(format!(
            "Unsupported HTTP target protocol: {}:",
            target.scheme()
        )));
    }
    if target.host_str().is_none() {
        return Err(OutboundHttpError::TargetBlocked(
            "HTTP target url requires a host".to_owned(),
        ));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_all_private_loopback_metadata_and_ipv6_transition_ranges() {
        let blocked = [
            "0.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
            "::ffff:0:127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().unwrap_or_else(|e| panic!("parse {raw}: {e}"));
            assert!(is_private_ip(ip), "expected {raw} to be blocked");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.254",
            "100.128.0.1",
            "172.32.0.1",
            "::ffff:93.184.216.34",
            "2606:2800:220:1:248:1893:25c8:1946",
        ];
        for raw in allowed {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(!is_private_ip(ip), "expected {raw} to be allowed");
        }
    }

    #[test]
    fn private_hostname_and_origin_rules() {
        assert!(is_private_hostname("localhost"));
        assert!(is_private_hostname("LOCALHOST."));
        assert!(is_private_hostname("api.localhost"));
        assert!(is_private_hostname("localhost.localdomain"));
        assert!(is_private_hostname("[::1]"));
        assert!(is_private_hostname("127.0.0.1"));
        assert!(!is_private_hostname("api.example.com"));

        let a = Url::parse("https://api.example.com/v1").unwrap();
        let b = Url::parse("https://API.EXAMPLE.COM:443/v2").unwrap();
        let c = Url::parse("https://api.example.com:8443/v2").unwrap();
        let d = Url::parse("http://api.example.com/v2").unwrap();
        assert!(same_origin(&a, &b));
        assert!(!same_origin(&a, &c));
        assert!(!same_origin(&a, &d));

        let allow = vec!["api.example.com".to_owned(), "*.svc.example.com".to_owned()];
        assert!(host_allowed("API.EXAMPLE.COM.", &allow));
        assert!(host_allowed("v1.svc.example.com", &allow));
        assert!(!host_allowed("svc.example.com", &allow));
        assert!(!host_allowed("evil-example.com", &allow));
        assert!(host_allowed("anything.test", &[]));
    }
}
