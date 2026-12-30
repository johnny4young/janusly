use std::net::IpAddr;
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use regex::Regex;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use crate::agentclient::Capability;
use crate::orgconfig::scrub_secret_shapes;

pub const ACCESS_TTL_SECS: i64 = 15 * 60;
pub const CODE_TTL_SECS: i64 = 60;
pub const REQUEST_TTL_SECS: i64 = 10 * 60;
pub const MAX_UNUSED_CLIENTS: i32 = 1000;
pub const MAX_PENDING_PER_CLIENT: i32 = 20;
pub const MAX_PENDING_REQUESTS: i32 = 10_000;
pub const EVICTION_MIN_AGE_SECS: i64 = 10 * 60;
pub const MAX_FORM_BYTES: usize = 8 << 10;
pub const RETRY_GRACE_SECS: i64 = 30;

pub const CODE_PREFIX: &str = "jly_code_";
pub const REFRESH_PREFIX: &str = "jly_refresh_";
pub const SCOPE_PREFIX: &str = "janusly:";

pub const CODE_REUSE_ACTION: &str = "oauth.code_reused";
pub const REFRESH_REUSE_ACTION: &str = "oauth.refresh_reused";

pub const GRANTABLE: &[Capability] = &[
    Capability::Read,
    Capability::Propose,
    Capability::Test,
    Capability::Publish,
    Capability::Operate,
];

static PLAIN_HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\[[0-9a-f:]+\]|[a-z0-9]([a-z0-9.-]*[a-z0-9])?)(:[0-9]{1,5})?$")
        .expect("valid host regex")
});

static CHALLENGE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{43}$").expect("valid challenge regex"));

static VERIFIER_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._~-]{43,128}$").expect("valid verifier regex"));

pub fn resolve_oauth_issuer_from_env() -> Option<String> {
    if std::env::var("JANUSLY_MCP_HTTP_ENABLED")
        .ok()
        .as_deref()
        .map(str::trim)
        != Some("true")
    {
        return None;
    }
    let base = std::env::var("JANUSLY_WEB_BASE_URL").ok()?;
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.username() != "" || parsed.password().is_some() {
        return None;
    }
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    let host = url_host_with_port(&parsed)?;
    Some(format!("{}://{host}", parsed.scheme()))
}

pub fn url_host_with_port(parsed: &Url) -> Option<String> {
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    match parsed.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_owned()),
    }
}

pub fn resource_url(issuer: &str) -> String {
    format!("{issuer}/mcp")
}

pub fn scope_names() -> Vec<String> {
    GRANTABLE
        .iter()
        .map(|cap| format!("{SCOPE_PREFIX}{}", cap.as_str()))
        .collect()
}

pub fn scope_string(capabilities: &[String]) -> String {
    capabilities
        .iter()
        .filter(|cap| Capability::parse(cap).is_some_and(|c| GRANTABLE.contains(&c)))
        .map(|cap| format!("{SCOPE_PREFIX}{cap}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_scopes(raw: &str) -> Option<Vec<String>> {
    let mut out = vec![Capability::Read.as_str().to_owned()];
    for scope in raw.split_whitespace() {
        let name = scope.strip_prefix(SCOPE_PREFIX)?;
        let cap = Capability::parse(name)?;
        if !GRANTABLE.contains(&cap) {
            return None;
        }
        if !out.iter().any(|existing| existing == name) {
            out.push(name.to_owned());
        }
    }
    Some(out)
}

/// Counts an IPv6 caller by its /64 prefix; IPv4 and unparseable values pass through.
pub fn address_bucket(address: &str) -> String {
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => {
            let mut segs = v6.segments();
            segs[4] = 0;
            segs[5] = 0;
            segs[6] = 0;
            segs[7] = 0;
            format!("{}/64", std::net::Ipv6Addr::from(segs))
        }
        _ => address.to_owned(),
    }
}

pub fn loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    let stripped = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    stripped.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

pub fn redirect_host_allowed(hostname: &str) -> bool {
    let raw = std::env::var("JANUSLY_OAUTH_ALLOWED_REDIRECT_HOSTS").unwrap_or_default();
    redirect_host_allowed_with_env(hostname, &raw)
}

fn redirect_host_allowed_with_env(hostname: &str, raw_env: &str) -> bool {
    let raw = raw_env.trim();
    if raw.is_empty() {
        return true;
    }
    let target = hostname.trim().to_ascii_lowercase();
    let target = target.trim_end_matches('.');
    if target.is_empty() {
        return false;
    }
    raw.split(',').any(|entry| {
        let candidate = entry.trim().to_ascii_lowercase();
        candidate.trim_end_matches('.') == target
    })
}

pub fn valid_redirect(raw: &str) -> bool {
    let env = std::env::var("JANUSLY_OAUTH_ALLOWED_REDIRECT_HOSTS").unwrap_or_default();
    valid_redirect_with_env(raw, &env)
}

fn valid_redirect_with_env(raw: &str, allowed_hosts_env: &str) -> bool {
    if raw.len() > 2000 || raw.contains('#') {
        return false;
    }
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    if parsed.username() != "" || parsed.password().is_some() || parsed.fragment().is_some() {
        return false;
    }
    let Some(host_with_port) = url_host_with_port(&parsed) else {
        return false;
    };
    // Compare raw authority before Url's punycode normalization so non-ASCII hosts fail.
    let authority = raw
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    if !PLAIN_HOST.is_match(authority) || !PLAIN_HOST.is_match(&host_with_port) {
        return false;
    }
    let hostname = parsed.host_str().unwrap_or("");
    match parsed.scheme() {
        "https" => {
            loopback_host(hostname) || redirect_host_allowed_with_env(hostname, allowed_hosts_env)
        }
        "http" => loopback_host(hostname),
        _ => false,
    }
}

pub fn redirect_matches(registered: &[String], presented: &str) -> bool {
    if registered.iter().any(|c| c == presented) {
        return true;
    }
    if !valid_redirect(presented) {
        return false;
    }
    let Ok(got) = Url::parse(presented) else {
        return false;
    };
    let got_host = got.host_str().unwrap_or("");
    if got.scheme() != "http" || !loopback_host(got_host) {
        return false;
    }
    registered.iter().any(|candidate| {
        Url::parse(candidate).is_ok_and(|want| {
            want.scheme() == "http"
                && want.host_str().unwrap_or("") == got_host
                && want.path() == got.path()
                && want.query() == got.query()
        })
    })
}

pub fn redirect_usable(registered: &[String], presented: &str) -> bool {
    redirect_matches(registered, presented) && valid_redirect(presented)
}

pub fn sanitize_client_name(raw: &str) -> String {
    let scrubbed = scrub_secret_shapes(raw);
    let ascii: String = scrubbed
        .chars()
        .filter(|&c| c.is_ascii() && (c == ' ' || c.is_ascii_graphic()))
        .collect();
    let trimmed = ascii.trim();
    if trimmed.is_empty() {
        return "MCP client".to_owned();
    }
    trimmed.chars().take(100).collect()
}

pub fn new_secret(prefix: &str) -> (String, Vec<u8>) {
    let mut raw = [0_u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let secret = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(raw));
    let dig = digest(&secret);
    (secret, dig)
}

pub fn digest(secret: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hasher.finalize().to_vec()
}

pub fn valid_challenge(challenge: &str) -> bool {
    CHALLENGE_PATTERN.is_match(challenge)
}

pub fn pkce_matches(verifier: &str, challenge: &str) -> bool {
    if !VERIFIER_PATTERN.is_match(verifier) {
        return false;
    }
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let computed = URL_SAFE_NO_PAD.encode(hasher.finalize());
    bool::from(computed.as_bytes().ct_eq(challenge.as_bytes()))
}

pub fn redirect_with(redirect: &str, values: &[(&str, &str)]) -> String {
    let Ok(mut parsed) = Url::parse(redirect) else {
        return redirect.to_owned();
    };
    let mut map: std::collections::BTreeMap<String, String> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    for &(key, val) in values {
        if !val.is_empty() {
            map.insert(key.to_owned(), val.to_owned());
        }
    }
    parsed.set_query(None);
    if !map.is_empty() {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in map {
            pairs.append_pair(&k, &v);
        }
    }
    parsed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_roundtrip() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let challenge = URL_SAFE_NO_PAD.encode(hasher.finalize());
        assert!(valid_challenge(&challenge));
        assert!(pkce_matches(verifier, &challenge));
        assert!(!pkce_matches(
            "wrong-verifier-padding-to-43-characters-minimum",
            &challenge
        ));
    }

    #[test]
    fn redirect_validation_and_loopback_port_matching() {
        assert!(valid_redirect_with_env(
            "http://127.0.0.1:49876/callback",
            ""
        ));
        assert!(valid_redirect_with_env("http://localhost:3000/cb", ""));
        assert!(!valid_redirect_with_env("http://example.com/cb", ""));
        assert!(valid_redirect_with_env("https://app.example.com/cb", ""));
        assert!(!valid_redirect_with_env(
            "https://evil.example.com/cb",
            "app.example.com"
        ));
        assert!(!valid_redirect_with_env(
            "https://app.example.com/cb#frag",
            ""
        ));

        let registered = vec!["http://127.0.0.1:1234/cb".to_owned()];
        assert!(redirect_matches(&registered, "http://127.0.0.1:5678/cb"));
        assert!(!redirect_matches(
            &registered,
            "http://127.0.0.1:5678/other"
        ));
    }

    #[test]
    fn scope_parsing_and_ipv6_bucketing() {
        assert_eq!(parse_scopes(""), Some(vec!["read".to_owned()]));
        assert_eq!(
            parse_scopes("janusly:propose janusly:test"),
            Some(vec![
                "read".to_owned(),
                "propose".to_owned(),
                "test".to_owned()
            ])
        );
        assert_eq!(parse_scopes("janusly:report"), None);
        assert_eq!(
            address_bucket("2001:db8:abcd:12::99"),
            "2001:db8:abcd:12::/64"
        );
        assert_eq!(address_bucket("127.0.0.1"), "127.0.0.1");
    }

    #[test]
    fn client_name_strips_non_ascii_and_falls_back() {
        assert_eq!(sanitize_client_name("  Cursor IDE 🚀  "), "Cursor IDE");
        assert_eq!(sanitize_client_name("   "), "MCP client");
    }
}
