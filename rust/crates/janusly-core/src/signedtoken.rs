use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use thiserror::Error;

use crate::tokenhmac::{SigningKeyRing, TokenHmacError};

#[derive(Debug, Error)]
#[error("Invalid signed token")]
pub struct SignedTokenError;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope<T> {
    pub purpose: String,
    pub payload: T,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEnvelope {
    purpose: String,
    payload: Box<RawValue>,
    issued_at: i64,
    expires_at: i64,
}

pub fn sign<T: Serialize>(
    ring: &SigningKeyRing,
    purpose: &str,
    payload: T,
    ttl_seconds: i64,
) -> Result<(String, Envelope<T>), SignedTokenError> {
    sign_at(ring, purpose, payload, ttl_seconds, Utc::now().timestamp())
}

pub fn sign_at<T: Serialize>(
    ring: &SigningKeyRing,
    purpose: &str,
    payload: T,
    ttl_seconds: i64,
    now_unix: i64,
) -> Result<(String, Envelope<T>), SignedTokenError> {
    if purpose.is_empty() || ttl_seconds <= 0 {
        return Err(SignedTokenError);
    }
    let expires_at = now_unix.checked_add(ttl_seconds).ok_or(SignedTokenError)?;
    let envelope = Envelope {
        purpose: purpose.to_owned(),
        payload,
        issued_at: now_unix,
        expires_at,
    };
    let token = ring.sign_json(&envelope).map_err(|_| SignedTokenError)?;
    Ok((token, envelope))
}

pub fn verify<T: DeserializeOwned>(
    ring: &SigningKeyRing,
    token: &str,
    expected_purpose: &str,
) -> Result<Envelope<T>, SignedTokenError> {
    verify_at(ring, token, expected_purpose, Utc::now().timestamp())
}

pub fn verify_at<T: DeserializeOwned>(
    ring: &SigningKeyRing,
    token: &str,
    expected_purpose: &str,
    now_unix: i64,
) -> Result<Envelope<T>, SignedTokenError> {
    let raw: RawEnvelope = ring.verify_json(token).map_err(|err| match err {
        TokenHmacError::Invalid | TokenHmacError::Config(_) => SignedTokenError,
    })?;
    if expected_purpose.is_empty()
        || raw.purpose != expected_purpose
        || raw.issued_at <= 0
        || raw.expires_at <= raw.issued_at
        || raw.expires_at <= now_unix
        || raw.payload.get().is_empty()
    {
        return Err(SignedTokenError);
    }
    let payload: T = serde_json::from_str(raw.payload.get()).map_err(|_| SignedTokenError)?;
    Ok(Envelope {
        purpose: raw.purpose,
        payload,
        issued_at: raw.issued_at,
        expires_at: raw.expires_at,
    })
}
