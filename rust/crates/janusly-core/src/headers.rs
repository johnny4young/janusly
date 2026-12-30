use std::collections::HashSet;
use std::net::IpAddr;

use http::HeaderMap;
use http::header::{self, HeaderName, HeaderValue};
use url::{Host, Url};
use uuid::Uuid;

const DEFAULT_ALLOWED_ORIGINS: &str =
    "http://localhost:5173,http://127.0.0.1:5173,http://localhost:5174,http://127.0.0.1:5174";

pub const ALLOW_METHODS_VALUE: &str = "GET,POST,PUT,DELETE,OPTIONS";
pub const ALLOW_HEADERS_VALUE: &str = "Content-Type, Authorization, x-org-id, x-user-id, x-janusly-csrf, x-request-id, Accept-Language, Last-Event-ID";
pub const EXPOSE_HEADERS_VALUE: &str = "Content-Disposition, X-Request-Id, X-Janusly-Truncated";
pub const HSTS_VALUE: &str = "max-age=31536000; includeSubDomains";
pub const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
pub const PERMISSIONS_POLICY: HeaderName = HeaderName::from_static("permissions-policy");

#[derive(Debug, Clone)]
pub struct BrowserHeadersPolicy {
    pub production: bool,
    pub allowed_origins: Vec<String>,
    pub content_security_policy: HeaderValue,
}

impl BrowserHeadersPolicy {
    pub fn from_env() -> Self {
        Self::load(|key| std::env::var(key).ok())
    }

    pub fn load<F>(getenv: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |name: &str| getenv(name).unwrap_or_default();
        let production = get("JANUSLY_ENV").trim().eq_ignore_ascii_case("production");
        let allowed_origins = compute_allowed_origins(
            &get("API_ALLOWED_ORIGINS"),
            &get("JANUSLY_WEB_BASE_URL"),
            production,
        );
        let connect_sources = browser_connect_sources(&get("JANUSLY_BROWSER_CONNECT_ORIGINS"));
        let csp = format!(
            "default-src 'self'; base-uri 'none'; object-src 'none'; frame-ancestors 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src {connect_sources}; form-action 'self'"
        );
        let content_security_policy =
            HeaderValue::from_str(&csp).expect("CSP policy contains only ASCII tokens");

        Self {
            production,
            allowed_origins,
            content_security_policy,
        }
    }

    pub fn is_allowed_origin(&self, origin: &str) -> bool {
        if origin.is_empty() {
            return false;
        }
        self.allowed_origins
            .iter()
            .any(|candidate| candidate == origin || (candidate == "*" && !self.production))
    }

    /// Applies Janusly's browser CORS, request-id, and security header contract.
    /// Any upstream CORS/security headers are replaced so browsers never see duplicates.
    pub fn apply_to_response(
        &self,
        headers: &mut HeaderMap,
        origin: Option<&str>,
        request_id: &str,
    ) {
        let extra_vary = collect_non_origin_vary(headers);
        let custom_expose = headers
            .get_all(header::ACCESS_CONTROL_EXPOSE_HEADERS)
            .iter()
            .next_back()
            .filter(|v| !v.is_empty())
            .cloned();

        headers.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        headers.remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
        headers.remove(header::ACCESS_CONTROL_ALLOW_METHODS);
        headers.remove(header::ACCESS_CONTROL_ALLOW_HEADERS);
        headers.remove(header::ACCESS_CONTROL_EXPOSE_HEADERS);
        headers.remove(header::VARY);
        headers.remove(&X_REQUEST_ID);

        if let Some(origin) = origin.filter(|o| self.is_allowed_origin(o))
            && let Ok(val) = HeaderValue::from_str(origin)
        {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
        }

        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static(ALLOW_METHODS_VALUE),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static(ALLOW_HEADERS_VALUE),
        );
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            custom_expose.unwrap_or_else(|| HeaderValue::from_static(EXPOSE_HEADERS_VALUE)),
        );
        if let Ok(req_id_val) = HeaderValue::from_str(request_id) {
            headers.insert(X_REQUEST_ID.clone(), req_id_val);
        }

        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        for token in extra_vary {
            if let Ok(val) = HeaderValue::from_str(&token) {
                headers.append(header::VARY, val);
            }
        }

        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if self.production {
            headers.insert(
                header::STRICT_TRANSPORT_SECURITY,
                HeaderValue::from_static(HSTS_VALUE),
            );
        } else {
            headers.remove(header::STRICT_TRANSPORT_SECURITY);
        }
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        if !headers.contains_key(header::REFERRER_POLICY) {
            headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("strict-origin-when-cross-origin"),
            );
        }
        headers.insert(
            PERMISSIONS_POLICY.clone(),
            HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            self.content_security_policy.clone(),
        );
    }
}

pub fn resolve_request_id(inbound: Option<&str>) -> String {
    if let Some(raw) = inbound {
        let trimmed = raw.trim();
        if is_valid_request_id(trimmed) {
            return trimmed.to_owned();
        }
    }
    Uuid::new_v4().to_string()
}

fn is_valid_request_id(value: &str) -> bool {
    let len = value.len();
    (1..=128).contains(&len)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn web_base_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = match parsed.host()? {
        Host::Domain(domain) => {
            if domain.is_empty() {
                return None;
            }
            domain.to_ascii_lowercase()
        }
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => format!("[{ip}]"),
    };
    match parsed.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

fn compute_allowed_origins(
    raw_allowed: &str,
    raw_web_base_url: &str,
    production: bool,
) -> Vec<String> {
    let configured = raw_allowed.trim();
    let source = if configured.is_empty() && !production {
        DEFAULT_ALLOWED_ORIGINS
    } else {
        configured
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in source.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    if let Some(base) = web_base_origin(raw_web_base_url)
        && seen.insert(base.clone())
    {
        out.push(base);
    }
    out
}

pub fn browser_connect_sources(raw: &str) -> String {
    let mut sources = vec!["'self'".to_owned(), "https:".to_owned(), "wss:".to_owned()];
    let mut seen: HashSet<String> = sources.iter().cloned().collect();

    for part in raw.split(',') {
        let candidate = part.trim();
        if candidate.is_empty() {
            continue;
        }
        let Ok(parsed) = Url::parse(candidate) else {
            continue;
        };
        if parsed.scheme() != "http"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || (!parsed.path().is_empty() && parsed.path() != "/")
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            continue;
        }
        let Some(host) = parsed.host() else {
            continue;
        };
        let (is_loopback, host_fmt) = match host {
            Host::Domain(domain) => {
                let lower = domain.to_ascii_lowercase();
                (lower == "localhost", lower)
            }
            Host::Ipv4(ip) => (IpAddr::V4(ip).is_loopback(), ip.to_string()),
            Host::Ipv6(ip) => (IpAddr::V6(ip).is_loopback(), format!("[{ip}]")),
        };
        if !is_loopback {
            continue;
        }
        let origin = match parsed.port() {
            Some(port) => format!("http://{host_fmt}:{port}"),
            None => format!("http://{host_fmt}"),
        };
        if seen.insert(origin.clone()) {
            sources.push(origin);
        }
    }

    sources.join(" ")
}

fn collect_non_origin_vary(headers: &HeaderMap) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for value in headers.get_all(header::VARY) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for token in raw.split(',') {
            let trimmed = token.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("origin") {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            if seen.insert(key) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn policy_from(pairs: &[(&str, &str)]) -> BrowserHeadersPolicy {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        BrowserHeadersPolicy::load(|k| map.get(k).cloned())
    }

    #[test]
    fn wildcard_refused_in_every_production_spelling() {
        for spelling in ["production", "Production", " production "] {
            let policy = policy_from(&[("API_ALLOWED_ORIGINS", "*"), ("JANUSLY_ENV", spelling)]);
            assert!(!policy.is_allowed_origin("https://attacker.example"));
        }
        let dev = policy_from(&[("API_ALLOWED_ORIGINS", "*"), ("JANUSLY_ENV", "development")]);
        assert!(dev.is_allowed_origin("https://attacker.example"));
    }

    #[test]
    fn web_base_url_normalized_and_allowed_in_production() {
        let policy = policy_from(&[
            ("JANUSLY_ENV", "production"),
            ("API_ALLOWED_ORIGINS", ""),
            (
                "JANUSLY_WEB_BASE_URL",
                "https://App.Janusly.Example:443/path",
            ),
        ]);
        assert!(policy.is_allowed_origin("https://app.janusly.example"));
        assert!(!policy.is_allowed_origin("https://attacker.example"));
        assert!(!policy.is_allowed_origin("http://localhost:5173"));
        assert!(!policy.is_allowed_origin("http://127.0.0.1:5174"));

        for bad in ["://bad", "http://:8080", "https://user:pw@app.example"] {
            assert_eq!(web_base_origin(bad), None);
        }
    }

    #[test]
    fn connect_origins_admit_only_explicit_loopback_http() {
        let sources = browser_connect_sources(
            "http://127.0.0.1:7431,http://localhost:7431,http://[::1]:7431,http://attacker.example:7431,http://127.0.0.1:7431/path,https://redundant.example",
        );
        for allowed in [
            "http://127.0.0.1:7431",
            "http://localhost:7431",
            "http://[::1]:7431",
        ] {
            assert!(sources.contains(allowed), "missing {allowed}: {sources}");
        }
        for rejected in ["attacker.example", "/path", "redundant.example"] {
            assert!(
                !sources.contains(rejected),
                "unexpected {rejected}: {sources}"
            );
        }
    }

    #[test]
    fn inbound_request_id_is_validated_or_replaced() {
        assert_eq!(resolve_request_id(Some("trace-abc-123")), "trace-abc-123");
        let replaced = resolve_request_id(Some("abc\r\nSet-Cookie: pwned"));
        assert_eq!(replaced.len(), 36);
        assert_ne!(replaced, "abc\r\nSet-Cookie: pwned");
    }

    #[test]
    fn apply_strips_duplicate_upstream_headers_and_preserves_extra_vary() {
        let policy = policy_from(&[]);
        let mut headers = HeaderMap::new();
        headers.append(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("http://localhost:5173"),
        );
        headers.append(
            header::VARY,
            HeaderValue::from_static("Origin, Accept-Encoding"),
        );
        headers.insert(
            header::SET_COOKIE,
            HeaderValue::from_static("janusly_session=abc; HttpOnly"),
        );

        policy.apply_to_response(&mut headers, Some("http://localhost:5173"), "req-1");

        assert_eq!(
            headers
                .get_all(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .iter()
                .count(),
            1
        );
        let vary_vals: Vec<&str> = headers
            .get_all(header::VARY)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(vary_vals, vec!["Origin", "Accept-Encoding"]);
        assert_eq!(
            headers
                .get(header::SET_COOKIE)
                .and_then(|v| v.to_str().ok()),
            Some("janusly_session=abc; HttpOnly")
        );
    }
}
