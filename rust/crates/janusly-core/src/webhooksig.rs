use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Splits a `t=...,v1=...` header into the raw timestamp and lowercased candidate digests.
pub fn parse_header(header: &str, timestamp_key: &str, sig_key: &str) -> (String, Vec<String>) {
    let mut timestamp_raw = String::new();
    let mut candidates = Vec::new();
    for part in header.split(',') {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        if key == timestamp_key {
            timestamp_raw = value.to_owned();
        } else if key == sig_key {
            candidates.push(value.to_ascii_lowercase());
        }
    }
    (timestamp_raw, candidates)
}

pub fn has_sha256_candidate(candidates: &[String]) -> bool {
    candidates
        .iter()
        .any(|c| c.len() == 64 && hex::decode(c).is_ok())
}

pub struct Posture<'a> {
    pub compose: &'a dyn Fn(&str, &str) -> String,
    pub tolerance_seconds: i64,
    pub timestamp_millis: bool,
    pub asymmetric_skew_reasons: bool,
}

/// Verifies an HMAC-SHA256 webhook signature against candidate digests.
/// Returns `Ok(timestamp_seconds)` or `Err(reason)`.
pub fn verify(
    timestamp_raw: &str,
    candidates: &[String],
    body: &str,
    secret: &str,
    now_unix_seconds: i64,
    posture: &Posture<'_>,
) -> Result<i64, &'static str> {
    if secret.is_empty() {
        return Err("missing_secret");
    }
    let mut timestamp_seconds = 0_i64;
    if posture.tolerance_seconds > 0 {
        let value = timestamp_raw
            .parse::<i64>()
            .map_err(|_| "malformed_header")?;
        if value <= 0 {
            return Err("malformed_header");
        }
        timestamp_seconds = if posture.timestamp_millis {
            value / 1000
        } else {
            value
        };
        let skew = now_unix_seconds - timestamp_seconds;
        if skew > posture.tolerance_seconds {
            return Err(if posture.asymmetric_skew_reasons {
                "expired"
            } else {
                "timestamp_skew"
            });
        }
        if skew < -posture.tolerance_seconds {
            return Err(if posture.asymmetric_skew_reasons {
                "future_timestamp"
            } else {
                "timestamp_skew"
            });
        }
    }

    let payload = (posture.compose)(timestamp_raw, body);
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(payload.as_bytes());
    let expected = mac.finalize().into_bytes();

    let mut saw_candidate = false;
    for candidate in candidates {
        if candidate.len() % 2 != 0 {
            continue;
        }
        let Ok(decoded) = hex::decode(candidate) else {
            continue;
        };
        if decoded.len() != expected.len() {
            continue;
        }
        saw_candidate = true;
        if bool::from(decoded.as_slice().ct_eq(expected.as_slice())) {
            return Ok(timestamp_seconds);
        }
    }

    if !saw_candidate {
        return Err("malformed_header");
    }
    Err("signature_mismatch")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_workos_style_signature_and_skew_reasons() {
        let secret = "whsec_test_secret";
        let body = r#"{"id":"evt_1"}"#;
        let now = 1_700_000_000_i64;
        let ts_ms = (now * 1000).to_string();
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{ts_ms}.{body}").as_bytes());
        let sig = hex::encode(mac.finalize().into_bytes());
        let header = format!("t={ts_ms}, v1={sig}");

        let (t, cands) = parse_header(&header, "t", "v1");
        assert!(has_sha256_candidate(&cands));
        let posture = Posture {
            compose: &|ts, b| format!("{ts}.{b}"),
            tolerance_seconds: 300,
            timestamp_millis: true,
            asymmetric_skew_reasons: true,
        };
        assert_eq!(verify(&t, &cands, body, secret, now, &posture), Ok(now));
        assert_eq!(
            verify(&t, &cands, body, secret, now + 301, &posture),
            Err("expired")
        );
        assert_eq!(
            verify(&t, &cands, body, secret, now - 301, &posture),
            Err("future_timestamp")
        );
        assert_eq!(
            verify(&t, &cands, "tampered", secret, now, &posture),
            Err("signature_mismatch")
        );
        assert_eq!(
            verify(&t, &cands, body, "", now, &posture),
            Err("missing_secret")
        );
    }
}
