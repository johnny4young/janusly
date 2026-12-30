use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use thiserror::Error;

const VERSION: &str = "v1";
const SECRET_ENV: &str = "JANUSLY_RESUME_TOKEN_SECRET";
const PREVIOUS_SECRETS_ENV: &str = "JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS";
const ALLOW_DEV_SECRET_ENV: &str = "JANUSLY_ALLOW_DEV_SIGNING_SECRET";
const DEV_SECRET: &str = "janusly-dev-resume-token-secret";

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error)]
pub enum TokenHmacError {
    #[error("invalid signed token envelope")]
    Invalid,
    #[error("{0}")]
    Config(String),
}

#[derive(Debug, Clone)]
pub struct SigningKeyRing {
    keys: Vec<String>,
}

impl SigningKeyRing {
    pub fn from_env() -> Result<Self, TokenHmacError> {
        Self::load(|k| std::env::var(k).ok())
    }

    pub fn load<F>(getenv: F) -> Result<Self, TokenHmacError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |name: &str| getenv(name).unwrap_or_default();
        let production = get("JANUSLY_ENV").trim().eq_ignore_ascii_case("production");
        let dev_fallback_explicit = get(ALLOW_DEV_SECRET_ENV) == "true";

        if production && dev_fallback_explicit {
            return Err(TokenHmacError::Config(format!(
                "{ALLOW_DEV_SECRET_ENV} must not be set when JANUSLY_ENV=production"
            )));
        }

        // Preserve exact surrounding whitespace on primary to match Go's signingKeys().
        let primary = get(SECRET_ENV);
        let previous = parse_previous_keys(&get(PREVIOUS_SECRETS_ENV));

        if primary.trim().is_empty() {
            if !previous.is_empty() {
                return Err(TokenHmacError::Config(format!(
                    "{PREVIOUS_SECRETS_ENV} cannot be set when {SECRET_ENV} is empty"
                )));
            }
            if production {
                return Err(TokenHmacError::Config(format!(
                    "{SECRET_ENV} is required when JANUSLY_ENV=production"
                )));
            }
            return Ok(Self {
                keys: vec![DEV_SECRET.to_owned()],
            });
        }

        let mut keys = Vec::with_capacity(1 + previous.len());
        keys.push(primary.clone());
        for prev in previous {
            if prev != primary {
                keys.push(prev);
            }
        }
        Ok(Self { keys })
    }

    pub fn from_keys(keys: Vec<String>) -> Result<Self, TokenHmacError> {
        if keys.is_empty() {
            return Err(TokenHmacError::Config(
                "at least one signing key is required".to_owned(),
            ));
        }
        Ok(Self { keys })
    }

    pub fn validate_listener<F>(getenv: F, http_host: &str) -> Result<(), TokenHmacError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |name: &str| getenv(name).unwrap_or_default();
        let has_secret = !get(SECRET_ENV).trim().is_empty();
        let dev_explicit = get(ALLOW_DEV_SECRET_ENV) == "true";
        if has_secret || dev_explicit || http_host == "127.0.0.1" || http_host == "::1" {
            return Ok(());
        }
        Err(TokenHmacError::Config(format!(
            "{SECRET_ENV} is required when listening on {http_host:?} (set it in .env, bind JANUSLY_HTTP_HOST=127.0.0.1, or set {ALLOW_DEV_SECRET_ENV}=true for local development)"
        )))
    }

    pub fn sign_json<T: Serialize>(&self, payload: &T) -> Result<String, TokenHmacError> {
        let raw = serde_json::to_vec(payload).map_err(|_| TokenHmacError::Invalid)?;
        let encoded = URL_SAFE_NO_PAD.encode(&raw);
        let signature = sign_payload_with_key(&self.keys[0], &encoded);
        Ok(format!("{VERSION}.{encoded}.{signature}"))
    }

    pub fn verify_json<T: DeserializeOwned>(&self, token: &str) -> Result<T, TokenHmacError> {
        let mut parts = token.split('.');
        let (Some(ver), Some(encoded), Some(sig), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(TokenHmacError::Invalid);
        };
        if ver != VERSION {
            return Err(TokenHmacError::Invalid);
        }
        if !self.any_key_matches(sig, |key| sign_payload_with_key(key, encoded)) {
            return Err(TokenHmacError::Invalid);
        }
        let decoded = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| TokenHmacError::Invalid)?;
        serde_json::from_slice(&decoded).map_err(|_| TokenHmacError::Invalid)
    }

    pub fn digest(&self, purpose: &str, data: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(digest_bytes_with_key(&self.keys[0], purpose, data))
    }

    pub fn verify_digest(&self, purpose: &str, data: &[u8], stored: &str) -> bool {
        if stored.is_empty() {
            return false;
        }
        self.any_key_matches(stored, |key| {
            URL_SAFE_NO_PAD.encode(digest_bytes_with_key(key, purpose, data))
        })
    }

    pub fn digest_hex(&self, purpose: &str, data: &[u8]) -> String {
        hex::encode(digest_bytes_with_key(&self.keys[0], purpose, data))
    }

    pub fn verify_digest_hex(&self, purpose: &str, data: &[u8], expected_hex: &str) -> bool {
        if expected_hex.is_empty() {
            return false;
        }
        self.any_key_matches(expected_hex, |key| {
            hex::encode(digest_bytes_with_key(key, purpose, data))
        })
    }

    /// Evaluates every key without short-circuiting so timing does not leak which key matched.
    fn any_key_matches<F>(&self, stored: &str, compute: F) -> bool
    where
        F: Fn(&str) -> String,
    {
        let stored_bytes = stored.as_bytes();
        let mut matched = false;
        for key in &self.keys {
            let candidate = compute(key);
            if constant_time_eq(stored_bytes, candidate.as_bytes()) {
                matched = true;
            }
        }
        matched
    }
}

pub const RESUME_TOKEN_MIN_TTL_SECONDS: i64 = 5 * 60;
pub const RESUME_TOKEN_DEFAULT_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeTokenPayload {
    pub org_id: String,
    pub run_id: String,
    pub node_id: String,
    pub purpose: String,
    #[serde(default)]
    pub issued_at: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub expires_at: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Copy)]
pub struct ResumeTokenBinding<'a> {
    pub org_id: &'a str,
    pub run_id: &'a str,
    pub node_id: &'a str,
    pub purpose: &'a str,
}

impl SigningKeyRing {
    pub fn sign_resume_token(
        &self,
        binding: ResumeTokenBinding<'_>,
        ttl_seconds: i64,
        now_unix: i64,
    ) -> Result<String, TokenHmacError> {
        if !(RESUME_TOKEN_MIN_TTL_SECONDS..=RESUME_TOKEN_DEFAULT_TTL_SECONDS).contains(&ttl_seconds)
        {
            return Err(TokenHmacError::Config(
                "Invalid resume token TTL".to_owned(),
            ));
        }
        let payload = ResumeTokenPayload {
            org_id: binding.org_id.to_owned(),
            run_id: binding.run_id.to_owned(),
            node_id: binding.node_id.to_owned(),
            purpose: binding.purpose.to_owned(),
            issued_at: now_unix,
            expires_at: now_unix + ttl_seconds,
        };
        self.sign_json(&payload)
    }

    pub fn verify_resume_token(
        &self,
        token: &str,
        expected: ResumeTokenBinding<'_>,
        now_unix: i64,
    ) -> Result<ResumeTokenPayload, TokenHmacError> {
        let payload: ResumeTokenPayload = self.verify_json(token)?;
        if payload.org_id != expected.org_id
            || payload.run_id != expected.run_id
            || payload.node_id != expected.node_id
            || payload.purpose != expected.purpose
            || payload.issued_at == 0
        {
            return Err(TokenHmacError::Invalid);
        }
        if payload.expires_at == 0 {
            if now_unix - payload.issued_at > RESUME_TOKEN_DEFAULT_TTL_SECONDS {
                return Err(TokenHmacError::Invalid);
            }
        } else if payload.expires_at <= payload.issued_at
            || payload.expires_at - payload.issued_at > RESUME_TOKEN_DEFAULT_TTL_SECONDS
            || payload.expires_at <= now_unix
        {
            return Err(TokenHmacError::Invalid);
        }
        Ok(payload)
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn sign_payload_with_key(key: &str, encoded_payload: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key size");
    mac.update(VERSION.as_bytes());
    mac.update(b".");
    mac.update(encoded_payload.as_bytes());
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

fn digest_bytes_with_key(key: &str, purpose: &str, data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).expect("HMAC accepts any key size");
    mac.update(purpose.as_bytes());
    mac.update(&[0u8]);
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn parse_previous_keys(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for field in raw.split([',', '\n', '\r']) {
        let key = field.trim();
        if !key.is_empty() && seen.insert(key.to_owned()) {
            out.push(key.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        id: String,
    }

    #[test]
    fn sign_and_verify_with_key_rotation() {
        let old_ring = SigningKeyRing::from_keys(vec!["secret-a".to_owned()]).unwrap();
        let token = old_ring
            .sign_json(&Sample {
                id: "sess-1".to_owned(),
            })
            .unwrap();
        assert!(token.starts_with("v1."));

        let rotated_ring =
            SigningKeyRing::from_keys(vec!["secret-b".to_owned(), "secret-a".to_owned()]).unwrap();
        let decoded: Sample = rotated_ring.verify_json(&token).unwrap();
        assert_eq!(
            decoded,
            Sample {
                id: "sess-1".to_owned()
            }
        );

        let wrong_ring = SigningKeyRing::from_keys(vec!["secret-c".to_owned()]).unwrap();
        assert!(wrong_ring.verify_json::<Sample>(&token).is_err());
    }

    #[test]
    fn production_requires_explicit_secret_and_refuses_dev_escape_hatch() {
        let map = |pairs: &[(&str, &str)]| {
            let m: HashMap<String, String> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |k: &str| m.get(k).cloned()
        };

        assert!(SigningKeyRing::load(map(&[("JANUSLY_ENV", "production")])).is_err());
        assert!(
            SigningKeyRing::load(map(&[
                ("JANUSLY_ENV", "production"),
                ("JANUSLY_RESUME_TOKEN_SECRET", "prod-secret"),
                ("JANUSLY_ALLOW_DEV_SIGNING_SECRET", "true"),
            ]))
            .is_err()
        );
        assert!(
            SigningKeyRing::load(map(&[("JANUSLY_RESUME_TOKEN_SECRET_PREVIOUS", "old-only")]))
                .is_err()
        );
    }

    #[test]
    fn resume_token_sign_verify_and_legacy_expiry() {
        let ring = SigningKeyRing::from_keys(vec!["resume-secret".to_owned()]).unwrap();
        let binding = ResumeTokenBinding {
            org_id: "org-1",
            run_id: "run-1",
            node_id: "form-1",
            purpose: "human_form",
        };
        let now = 1_700_000_000_i64;
        let tok = ring.sign_resume_token(binding, 3600, now).unwrap();
        assert!(ring.verify_resume_token(&tok, binding, now + 3599).is_ok());
        assert!(ring.verify_resume_token(&tok, binding, now + 3600).is_err());
        assert!(
            ring.verify_resume_token(
                &tok,
                ResumeTokenBinding {
                    node_id: "other",
                    ..binding
                },
                now + 10,
            )
            .is_err()
        );

        // Legacy token without expiresAt stays valid at exactly 7 days, invalid 1s later.
        let legacy = ring
            .sign_json(&ResumeTokenPayload {
                org_id: "org-1".to_owned(),
                run_id: "run-1".to_owned(),
                node_id: "form-1".to_owned(),
                purpose: "human_form".to_owned(),
                issued_at: now,
                expires_at: 0,
            })
            .unwrap();
        assert!(
            ring.verify_resume_token(&legacy, binding, now + RESUME_TOKEN_DEFAULT_TTL_SECONDS)
                .is_ok()
        );
        assert!(
            ring.verify_resume_token(&legacy, binding, now + RESUME_TOKEN_DEFAULT_TTL_SECONDS + 1)
                .is_err()
        );
    }
}
