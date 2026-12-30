use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use http::Method;
use http::header::{HeaderMap, HeaderName, HeaderValue, LOCATION};
use janusly_core::ssrf::{
    DEFAULT_HTTP_MAX_REDIRECTS, DEFAULT_HTTP_MAX_RESPONSE_BYTES, DEFAULT_HTTP_TIMEOUT_MS,
    MAX_HTTP_MAX_REDIRECTS, MAX_HTTP_MAX_RESPONSE_BYTES, MAX_HTTP_TIMEOUT_MS, MAX_PINNED_IPS,
    OutboundHttpError, is_private_hostname, is_private_ip, normalize_hostname, same_origin,
    validate_target_url,
};
use reqwest::redirect::Policy;
use reqwest::tls;
use url::Url;

/// Part of the remaining time that opening one connection may take.
const CONNECT_SHARE: f64 = 0.9;

pub type ResolveFuture = Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, String>> + Send>>;
pub type DnsResolver = Box<dyn Fn(String, u16) -> ResolveFuture + Send + Sync>;

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub method: Method,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: Option<u64>,
    pub max_response_bytes: Option<usize>,
    pub max_redirects: Option<usize>,
    pub disable_redirects: bool,
    pub discard_body: bool,
    /// Reads the whole body but keeps only its first bytes.
    pub preview_bytes: Option<usize>,
    pub extra_sensitive_headers: Vec<String>,
    /// Set once a request may have reached the peer.
    pub dispatched: Option<Arc<AtomicBool>>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            method: Method::GET,
            headers: Vec::new(),
            body: None,
            timeout_ms: None,
            max_response_bytes: None,
            max_redirects: None,
            disable_redirects: false,
            discard_body: false,
            preview_bytes: None,
            extra_sensitive_headers: Vec::new(),
            dispatched: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FetchResult {
    pub status_code: u16,
    pub body: String,
    pub body_bytes: Vec<u8>,
    /// Bytes received, which a preview may not keep.
    pub total_bytes: usize,
    pub ok: bool,
    pub content_type: String,
    pub headers: HeaderMap,
    /// A redirect turned the request into a GET, so the status does not say
    /// whether the original write was applied.
    pub method_changed: bool,
}

pub struct OutboundPolicy {
    pub allow_private: bool,
    pub resolver: DnsResolver,
}

impl OutboundPolicy {
    pub fn from_env() -> Self {
        let allow_private = std::env::var("ALLOW_PRIVATE_HTTP_TARGETS").as_deref() == Ok("true");
        Self {
            allow_private,
            resolver: Box::new(system_dns_resolve),
        }
    }
}

fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut cur = err.source();
    while let Some(src) = cur {
        out.push_str(": ");
        out.push_str(&src.to_string());
        cur = src.source();
    }
    out
}

fn system_dns_resolve(host: String, port: u16) -> ResolveFuture {
    Box::pin(async move {
        let addrs = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| e.to_string())?;
        Ok(addrs.map(|sa| sa.ip()).collect())
    })
}

pub async fn fetch_http_target(
    raw_url: &str,
    opts: FetchOptions,
) -> Result<FetchResult, OutboundHttpError> {
    fetch_http_target_with_policy(raw_url, opts, &OutboundPolicy::from_env()).await
}

pub async fn fetch_http_target_with_policy(
    raw_url: &str,
    opts: FetchOptions,
    policy: &OutboundPolicy,
) -> Result<FetchResult, OutboundHttpError> {
    let timeout_ms = opts.timeout_ms.unwrap_or(DEFAULT_HTTP_TIMEOUT_MS);
    if timeout_ms == 0 || timeout_ms > MAX_HTTP_TIMEOUT_MS {
        return Err(OutboundHttpError::InvalidOptions(format!(
            "HTTP timeoutMs exceeds platform maximum {MAX_HTTP_TIMEOUT_MS}"
        )));
    }
    let max_bytes = opts
        .max_response_bytes
        .unwrap_or(DEFAULT_HTTP_MAX_RESPONSE_BYTES);
    if max_bytes == 0 || max_bytes > MAX_HTTP_MAX_RESPONSE_BYTES {
        return Err(OutboundHttpError::InvalidOptions(format!(
            "HTTP maxResponseBytes exceeds platform maximum {MAX_HTTP_MAX_RESPONSE_BYTES}"
        )));
    }
    let max_redirects = opts.max_redirects.unwrap_or(DEFAULT_HTTP_MAX_REDIRECTS);
    if max_redirects > MAX_HTTP_MAX_REDIRECTS {
        return Err(OutboundHttpError::InvalidOptions(format!(
            "HTTP maxRedirects must be between 0 and {MAX_HTTP_MAX_REDIRECTS}"
        )));
    }

    let start_url = validate_target_url(raw_url)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    let mut current_url = start_url.clone();
    let mut current_method = opts.method.clone();
    let mut current_body = opts.body.clone();
    let mut current_headers = build_header_map(&opts.headers)?;
    let mut redirects_followed = 0usize;

    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(OutboundHttpError::Timeout(timeout_ms))?;
        if remaining.is_zero() {
            return Err(OutboundHttpError::Timeout(timeout_ms));
        }

        let pinned_addrs = resolve_and_pin(&current_url, policy, remaining, timeout_ms).await?;

        // Shorter than the whole limit, so that a connection that never opened is
        // told apart from a request that may have arrived.
        let mut builder = reqwest::Client::builder()
            .connect_timeout(remaining.mul_f64(CONNECT_SHARE))
            .redirect(Policy::none())
            .min_tls_version(tls::Version::TLS_1_2)
            .timeout(remaining)
            .no_proxy();

        if let Some((raw_host, normalized, addrs)) = pinned_addrs {
            builder = builder.resolve_to_addrs(&raw_host, &addrs);
            if normalized != raw_host {
                builder = builder.resolve_to_addrs(&normalized, &addrs);
            }
        }

        let client = builder
            .build()
            .map_err(|e| OutboundHttpError::Transport(format!("build outbound client: {e}")))?;

        let mut req = client
            .request(current_method.clone(), current_url.clone())
            .headers(current_headers.clone());
        if let Some(ref payload) = current_body {
            req = req.body(payload.clone());
        }

        let sent_before = opts
            .dispatched
            .as_ref()
            .is_some_and(|flag| flag.swap(true, Ordering::AcqRel));
        let mut res = match tokio::time::timeout(remaining, req.send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                // Without a connection this hop sent nothing.
                if err.is_connect()
                    && let Some(flag) = &opts.dispatched
                {
                    flag.store(sent_before, Ordering::Release);
                }
                if err.is_timeout() {
                    return Err(OutboundHttpError::Timeout(timeout_ms));
                }
                let chain = format_error_chain(&err);
                let lower = chain.to_ascii_lowercase();
                if lower.contains("dns")
                    || lower.contains("failed to lookup address")
                    || lower.contains("nodename nor servname")
                    || lower.contains("name or service not known")
                {
                    let host = current_url.host_str().unwrap_or("");
                    return Err(OutboundHttpError::DnsFailure(format!(
                        "HTTP target did not resolve to any address: {host}"
                    )));
                }
                return Err(OutboundHttpError::Transport(chain));
            }
            Err(_) => return Err(OutboundHttpError::Timeout(timeout_ms)),
        };

        let status = res.status();
        if is_redirect_status(status.as_u16())
            && !opts.disable_redirects
            && let Some(loc_raw) = res.headers().get(LOCATION).and_then(|v| v.to_str().ok())
        {
            let next_url = current_url.join(loc_raw).map_err(|e| {
                OutboundHttpError::TargetBlocked(format!("invalid redirect target: {e}"))
            })?;

            if redirects_followed >= max_redirects {
                return Err(OutboundHttpError::RedirectLimitExceeded {
                    from: current_url.to_string(),
                    to: next_url.to_string(),
                });
            }
            let next_url = validate_target_url(next_url.as_str())?;

            if !same_origin(&start_url, &next_url) {
                strip_sensitive_headers(&mut current_headers, &opts.extra_sensitive_headers);
            }

            match status.as_u16() {
                303 => {
                    current_method = Method::GET;
                    current_body = None;
                }
                301 | 302 if current_method == Method::POST => {
                    current_method = Method::GET;
                    current_body = None;
                }
                _ => {}
            }

            current_url = next_url;
            redirects_followed += 1;
            continue;
        }

        let content_type = res
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let response_headers = res.headers().clone();
        let status_code = status.as_u16();
        let ok = (200..300).contains(&status_code);

        if opts.discard_body {
            let mut drained = 0usize;
            while drained < 4096 {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(OutboundHttpError::Timeout(timeout_ms));
                };
                match tokio::time::timeout(rem, res.chunk()).await {
                    Ok(Ok(Some(chunk))) => drained += chunk.len(),
                    Ok(Ok(None)) => break,
                    Ok(Err(_)) | Err(_) => break,
                }
            }
            return Ok(FetchResult {
                status_code,
                body: String::new(),
                body_bytes: Vec::new(),
                total_bytes: drained,
                ok,
                content_type,
                headers: response_headers,
                method_changed: current_method != opts.method,
            });
        }

        let mut buf = Vec::new();
        let mut total = 0usize;
        let keep = opts.preview_bytes.unwrap_or(max_bytes);
        loop {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .ok_or(OutboundHttpError::Timeout(timeout_ms))?;
            match tokio::time::timeout(rem, res.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    total += chunk.len();
                    if total > max_bytes {
                        let actual = total.min(max_bytes + 1);
                        return Err(OutboundHttpError::ResponseTooLarge {
                            actual,
                            cap: max_bytes,
                        });
                    }
                    let room = keep.saturating_sub(buf.len()).min(chunk.len());
                    buf.extend_from_slice(&chunk[..room]);
                }
                Ok(Ok(None)) => break,
                Ok(Err(err)) => {
                    if err.is_timeout() {
                        return Err(OutboundHttpError::Timeout(timeout_ms));
                    }
                    return Err(OutboundHttpError::Transport(err.to_string()));
                }
                Err(_) => return Err(OutboundHttpError::Timeout(timeout_ms)),
            }
        }

        let body = String::from_utf8_lossy(&buf).into_owned();
        return Ok(FetchResult {
            status_code,
            body,
            body_bytes: buf,
            total_bytes: total,
            ok,
            content_type,
            headers: response_headers,
            method_changed: current_method != opts.method,
        });
    }
}

async fn resolve_and_pin(
    target: &Url,
    policy: &OutboundPolicy,
    remaining: Duration,
    timeout_ms: u64,
) -> Result<Option<(String, String, Vec<SocketAddr>)>, OutboundHttpError> {
    if policy.allow_private {
        return Ok(None);
    }
    let raw_host = target.host_str().ok_or_else(|| {
        OutboundHttpError::TargetBlocked("HTTP target url requires a host".to_owned())
    })?;
    let raw_lower = raw_host.to_ascii_lowercase();
    let normalized = normalize_hostname(raw_host);
    if is_private_hostname(&normalized) {
        return Err(OutboundHttpError::TargetBlocked(format!(
            "HTTP target is private and blocked: {raw_host}"
        )));
    }
    let port = target.port_or_known_default().unwrap_or(80);
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        if is_private_ip(ip) {
            return Err(OutboundHttpError::TargetBlocked(format!(
                "HTTP target is private and blocked: {raw_host}"
            )));
        }
        return Ok(Some((
            raw_lower,
            normalized,
            vec![SocketAddr::new(ip, port)],
        )));
    }

    let ips =
        match tokio::time::timeout(remaining, (policy.resolver)(normalized.clone(), port)).await {
            Ok(Ok(list)) => list,
            Ok(Err(_)) => {
                return Err(OutboundHttpError::DnsFailure(format!(
                    "HTTP target did not resolve to any address: {raw_host}"
                )));
            }
            Err(_) => return Err(OutboundHttpError::Timeout(timeout_ms)),
        };

    if ips.iter().any(|ip| is_private_ip(*ip)) {
        return Err(OutboundHttpError::TargetBlocked(format!(
            "HTTP target resolves to a private address and is blocked: {raw_host}"
        )));
    }
    if ips.is_empty() {
        return Err(OutboundHttpError::DnsFailure(format!(
            "HTTP target did not resolve to any address: {raw_host}"
        )));
    }

    let pinned: Vec<SocketAddr> = ips
        .into_iter()
        .take(MAX_PINNED_IPS)
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    Ok(Some((raw_lower, normalized, pinned)))
}

fn build_header_map(headers: &[(String, String)]) -> Result<HeaderMap, OutboundHttpError> {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| OutboundHttpError::InvalidOptions(format!("invalid header name: {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| OutboundHttpError::InvalidOptions(format!("invalid header value: {e}")))?;
        map.insert(name, val);
    }
    Ok(map)
}

fn strip_sensitive_headers(headers: &mut HeaderMap, extra: &[String]) {
    headers.remove(http::header::AUTHORIZATION);
    headers.remove(http::header::PROXY_AUTHORIZATION);
    headers.remove(http::header::COOKIE);
    for raw in extra {
        if !raw.is_empty()
            && let Ok(name) = HeaderName::from_bytes(raw.as_bytes())
        {
            headers.remove(name);
        }
    }
}

fn is_redirect_status(code: u16) -> bool {
    matches!(code, 301 | 302 | 303 | 307 | 308)
}
