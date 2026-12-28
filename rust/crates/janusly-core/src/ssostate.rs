use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use url::Url;

use crate::signedtoken::{self, Envelope, SignedTokenError};
use crate::tokenhmac::SigningKeyRing;

pub const PURPOSE: &str = "sso_state";
pub const TTL_SECONDS: i64 = 10 * 60;
pub const BROWSER_COOKIE_NAME: &str = "janusly_sso_state";
pub const WORKOS_DEFAULT_AUTHORIZE_URL: &str = "https://api.workos.com/sso/authorize";
pub const WORKOS_DEFAULT_TOKEN_URL: &str = "https://api.workos.com/sso/token";
pub const WORKOS_API_VERSION: &str = "2024-07-01";

/// Field order matches Go's `ssostate.Payload` wire order for cross-runtime HMAC compatibility.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Payload {
    pub org_id: String,
    pub nonce: String,
    pub callback_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub oauth_request_id: String,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub value: String,
    pub expires_at: DateTime<Utc>,
}

pub fn create(
    ring: &SigningKeyRing,
    org_id: &str,
    nonce: &str,
    callback_url: &str,
    oauth_request_id: &str,
) -> Result<Token, SignedTokenError> {
    if org_id.is_empty() || nonce.is_empty() || callback_url.is_empty() {
        return Err(SignedTokenError);
    }
    let (value, envelope) = signedtoken::sign(
        ring,
        PURPOSE,
        Payload {
            org_id: org_id.to_owned(),
            nonce: nonce.to_owned(),
            callback_url: callback_url.to_owned(),
            oauth_request_id: oauth_request_id.to_owned(),
        },
        TTL_SECONDS,
    )?;
    let expires_at = Utc
        .timestamp_opt(envelope.expires_at, 0)
        .single()
        .ok_or(SignedTokenError)?;
    Ok(Token { value, expires_at })
}

pub fn verify(ring: &SigningKeyRing, value: &str) -> Result<Envelope<Payload>, SignedTokenError> {
    let envelope = signedtoken::verify::<Payload>(ring, value, PURPOSE)?;
    if envelope.payload.org_id.is_empty()
        || envelope.payload.nonce.is_empty()
        || envelope.payload.callback_url.is_empty()
    {
        return Err(SignedTokenError);
    }
    Ok(envelope)
}

pub fn browser_cookie(nonce: &str, secure: bool) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(nonce.as_bytes()).collect();
    let mut value = format!(
        "{BROWSER_COOKIE_NAME}={encoded}; Path=/; HttpOnly; SameSite=Lax; Max-Age={TTL_SECONDS}"
    );
    if secure {
        value.push_str("; Secure");
    }
    value
}

pub fn clear_browser_cookie(secure: bool) -> String {
    let mut value = format!("{BROWSER_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        value.push_str("; Secure");
    }
    value
}

pub fn browser_binding_matches(cookie_nonce: &str, state_nonce: &str) -> bool {
    if cookie_nonce.is_empty() || state_nonce.is_empty() {
        return false;
    }
    bool::from(cookie_nonce.as_bytes().ct_eq(state_nonce.as_bytes()))
}

pub fn build_workos_authorize_url(
    authorize_base: &str,
    client_id: &str,
    connection_id: &str,
    redirect_uri: &str,
    state: &str,
) -> Result<String, String> {
    if client_id.is_empty() {
        return Err("WORKOS_CLIENT_ID is not set".to_owned());
    }
    let mut parsed =
        Url::parse(authorize_base).map_err(|e| format!("parse WorkOS authorization URL: {e}"))?;
    // Match Go's url.Values.Encode() alphabetical parameter order.
    let mut existing: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            !matches!(
                k.as_ref(),
                "client_id" | "connection" | "redirect_uri" | "response_type" | "state"
            )
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    existing.push(("client_id".to_owned(), client_id.to_owned()));
    existing.push(("connection".to_owned(), connection_id.to_owned()));
    existing.push(("redirect_uri".to_owned(), redirect_uri.to_owned()));
    existing.push(("response_type".to_owned(), "code".to_owned()));
    existing.push(("state".to_owned(), state.to_owned()));
    existing.sort_by(|a, b| a.0.cmp(&b.0));

    parsed.set_query(None);
    {
        let mut pairs = parsed.query_pairs_mut();
        for (k, v) in existing {
            pairs.append_pair(&k, &v);
        }
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenhmac::SigningKeyRing;

    #[test]
    fn roundtrip_sso_state_and_binding_cookie() {
        let ring = SigningKeyRing::from_keys(vec!["test-secret-32-bytes-minimum-padding".into()])
            .unwrap();
        let tok = create(
            &ring,
            "org-1",
            "0123456789abcdef",
            "https://app.example.com/auth/sso/callback",
            "",
        )
        .unwrap();
        let env = verify(&ring, &tok.value).unwrap();
        assert_eq!(env.payload.org_id, "org-1");
        assert_eq!(env.payload.nonce, "0123456789abcdef");
        assert!(env.payload.oauth_request_id.is_empty());

        assert!(browser_binding_matches("abc", "abc"));
        assert!(!browser_binding_matches("abc", "abd"));
        assert!(!browser_binding_matches("", ""));
        assert!(browser_cookie("abc", true).contains("; Secure"));
        assert!(clear_browser_cookie(false).contains("Max-Age=0"));
    }

    #[test]
    fn workos_authorize_url_matches_alphabetical_query_order() {
        let url = build_workos_authorize_url(
            WORKOS_DEFAULT_AUTHORIZE_URL,
            "client_123",
            "conn_456",
            "https://app.example.com/auth/sso/callback",
            "state_tok",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://api.workos.com/sso/authorize?client_id=client_123&connection=conn_456&redirect_uri=https%3A%2F%2Fapp.example.com%2Fauth%2Fsso%2Fcallback&response_type=code&state=state_tok"
        );
    }
}
