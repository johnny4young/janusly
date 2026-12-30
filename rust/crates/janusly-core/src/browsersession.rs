use http::HeaderMap;
use http::header;
use serde::{Deserialize, Serialize};

use crate::headers::BrowserHeadersPolicy;
use crate::signedtoken;
use crate::tokenhmac::SigningKeyRing;

pub const PURPOSE: &str = "sso_session";
pub const COOKIE_NAME: &str = "janusly_session";
pub const CSRF_HEADER: &str = "x-janusly-csrf";
pub const ERR_INVALID_CSRF: &str = "Forbidden: invalid browser session origin";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenPayload {
    session_id: String,
}

pub fn create_token(
    ring: &SigningKeyRing,
    session_id: &str,
    ttl_seconds: i64,
) -> Result<String, signedtoken::SignedTokenError> {
    if session_id.is_empty() {
        return Err(signedtoken::SignedTokenError);
    }
    let (token, _) = signedtoken::sign(
        ring,
        PURPOSE,
        TokenPayload {
            session_id: session_id.to_owned(),
        },
        ttl_seconds,
    )?;
    Ok(token)
}

pub fn read_session_id(ring: &SigningKeyRing, headers: &HeaderMap) -> Option<String> {
    let raw_cookie = extract_cookie(headers, COOKIE_NAME)?;
    if raw_cookie.is_empty() {
        return None;
    }
    // Go's SessionCookie encodes with url.QueryEscape, while http.Request.Cookie
    // returns the cookie value verbatim (Wait: Go's ReadSessionID passes cookie.Value
    // directly, so handle raw value first and URL-decoded fallback if percent-encoded).
    if let Ok(env) = signedtoken::verify::<TokenPayload>(ring, &raw_cookie, PURPOSE)
        && !env.payload.session_id.is_empty()
    {
        return Some(env.payload.session_id);
    }
    let decoded = url::form_urlencoded::parse(format!("v={raw_cookie}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())?;
    if decoded != raw_cookie
        && let Ok(env) = signedtoken::verify::<TokenPayload>(ring, &decoded, PURPOSE)
        && !env.payload.session_id.is_empty()
    {
        return Some(env.payload.session_id);
    }
    None
}

pub fn require_csrf(
    headers: &HeaderMap,
    policy: &BrowserHeadersPolicy,
) -> Result<(), &'static str> {
    let csrf_ok = headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) == Some("1");
    let origin_ok = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|origin| policy.is_allowed_origin(origin));
    if csrf_ok && origin_ok {
        Ok(())
    } else {
        Err(ERR_INVALID_CSRF)
    }
}

pub fn session_cookie(token: &str, ttl_seconds: i64) -> String {
    cookie_value(token, ttl_seconds.max(0), secure_cookie())
}

pub fn clear_cookie() -> String {
    cookie_value("", 0, secure_cookie())
}

pub fn secure_cookie() -> bool {
    match std::env::var("JANUSLY_SESSION_COOKIE_SECURE")
        .ok()
        .as_deref()
    {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    std::env::var("JANUSLY_WEB_BASE_URL")
        .ok()
        .and_then(|raw| url::Url::parse(&raw).ok())
        .is_some_and(|u| u.scheme() == "https")
}

fn cookie_value(token: &str, ttl_seconds: i64, secure: bool) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(token.as_bytes()).collect();
    let mut value =
        format!("{COOKIE_NAME}={encoded}; Path=/; HttpOnly; SameSite=Lax; Max-Age={ttl_seconds}");
    if secure {
        value.push_str("; Secure");
    }
    value
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == name
            {
                let v = v.trim();
                let unquoted = v
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(v);
                return Some(unquoted.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    #[test]
    fn roundtrip_session_cookie_extraction() {
        let ring = SigningKeyRing::from_keys(vec!["test-secret".to_owned()]).unwrap();
        let token = create_token(&ring, "sess-abc-123", 3600).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("other=1; {COOKIE_NAME}={token}; theme=dark")).unwrap(),
        );
        assert_eq!(
            read_session_id(&ring, &headers).as_deref(),
            Some("sess-abc-123")
        );
    }

    #[test]
    fn verifies_wire_format_session_cookie_vector() {
        let ring = SigningKeyRing::from_keys(vec!["cross-runtime-secret".to_owned()]).unwrap();
        let go_token = "v1.eyJwdXJwb3NlIjoic3NvX3Nlc3Npb24iLCJwYXlsb2FkIjp7InNlc3Npb25JZCI6InNlc3MtY3Jvc3MtMSJ9LCJpc3N1ZWRBdCI6MTcwMDAwMDAwMCwiZXhwaXJlc0F0Ijo0MTAyNDQ0ODAwfQ.aPeRcnQw9sF4iCYDuysXuB4IqIcW2EmM_4mYa3hMQVU";
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{COOKIE_NAME}={go_token}")).unwrap(),
        );
        assert_eq!(
            read_session_id(&ring, &headers).as_deref(),
            Some("sess-cross-1")
        );
    }

    #[test]
    fn cookie_formatting_attributes_contract() {
        assert_eq!(
            cookie_value("", 0, false),
            "janusly_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
        );
        assert_eq!(
            cookie_value("v1.a.b", 3600, true),
            "janusly_session=v1.a.b; Path=/; HttpOnly; SameSite=Lax; Max-Age=3600; Secure"
        );
    }
}
