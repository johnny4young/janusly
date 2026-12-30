use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::orgcatalog::is_sensitive_key;

pub const QUEUE_LAG_WARN_SECONDS_DEFAULT: i64 = 60;
pub const MAINTENANCE_QUEUE_LAG_WARN_SECONDS_DEFAULT: i64 = 300;
pub const QUEUE_LAG_WARN_SECONDS_MAX: i64 = 86_400;
pub const WORKER_HEARTBEAT_INTERVAL_SECS: i64 = 15;
pub const WORKER_STALE_AFTER_SECS: i64 = 4 * WORKER_HEARTBEAT_INTERVAL_SECS;

pub const CLUSTER_MEMBERS_MAX_LIMIT: usize = 100;
pub const CLOSE_REASON_MAX_RUNES: usize = 280;
pub const TRIGGER_EVENTS_DEFAULT_LIMIT: i32 = 25;
pub const TRIGGER_EVENTS_MAX_LIMIT: i32 = 100;
pub const TRIGGER_PAYLOAD_PREVIEW_MAX_BYTES: usize = 512;
pub const REDACTED_PLACEHOLDER: &str = "[redacted]";

pub fn resolve_queue_warn_seconds<F: Fn(&str) -> Option<String>>(
    env_name: &str,
    fallback: i64,
    lookup_env: &F,
) -> i64 {
    let Some(raw) = lookup_env(env_name) else {
        return fallback;
    };
    if raw.is_empty() {
        return fallback;
    }
    match raw.parse::<i64>() {
        Ok(n) if (1..=QUEUE_LAG_WARN_SECONDS_MAX).contains(&n) => n,
        _ => fallback,
    }
}

pub fn resolve_queue_lag_warn_seconds<F: Fn(&str) -> Option<String>>(lookup_env: &F) -> i64 {
    resolve_queue_warn_seconds(
        "JANUSLY_QUEUE_LAG_WARN_SECONDS",
        QUEUE_LAG_WARN_SECONDS_DEFAULT,
        lookup_env,
    )
}

pub fn resolve_maintenance_queue_lag_warn_seconds<F: Fn(&str) -> Option<String>>(
    lookup_env: &F,
) -> i64 {
    resolve_queue_warn_seconds(
        "JANUSLY_MAINTENANCE_QUEUE_LAG_WARN_SECONDS",
        MAINTENANCE_QUEUE_LAG_WARN_SECONDS_DEFAULT,
        lookup_env,
    )
}

pub fn classify_worker_fleet_status(live: usize, stale: usize) -> &'static str {
    if live == 0 {
        "unhealthy"
    } else if stale > 0 {
        "degraded"
    } else {
        "healthy"
    }
}

pub fn parse_positive_int_clamped(raw: &str, max: usize) -> Option<usize> {
    let n = raw.parse::<isize>().ok()?;
    if n <= 0 {
        return None;
    }
    let u = n as usize;
    Some(u.min(max))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReasonError {
    Invalid,
}

pub fn validate_close_reason(raw: Option<&Value>) -> Result<Option<String>, CloseReasonError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(text) = val.as_str() else {
        return Err(CloseReasonError::Invalid);
    };
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > CLOSE_REASON_MAX_RUNES
        || trimmed
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(CloseReasonError::Invalid);
    }
    Ok(Some(trimmed.to_owned()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDlqIdsError {
    Required,
    CapExceeded,
    InvalidEntries,
}

pub fn validate_bulk_dlq_ids(raw: Option<&[Value]>) -> Result<Vec<String>, BulkDlqIdsError> {
    let Some(items) = raw else {
        return Err(BulkDlqIdsError::Required);
    };
    if items.is_empty() {
        return Err(BulkDlqIdsError::Required);
    }
    if items.len() > CLUSTER_MEMBERS_MAX_LIMIT {
        return Err(BulkDlqIdsError::CapExceeded);
    }
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err(BulkDlqIdsError::InvalidEntries);
        };
        if s.is_empty() {
            return Err(BulkDlqIdsError::InvalidEntries);
        }
        ids.push(s.to_owned());
    }
    Ok(ids)
}

pub fn redact_sensitive_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(redact_sensitive_keys).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_key(k) {
                    out.insert(k.clone(), Value::String(REDACTED_PLACEHOLDER.to_owned()));
                } else {
                    out.insert(k.clone(), redact_sensitive_keys(v));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn truncate_utf8_preview(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    if max_bytes <= 3 {
        return s[..max_bytes].to_owned();
    }
    let mut cut = max_bytes - 3;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &s[..cut])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerEventPreview {
    pub provider: Option<String>,
    pub event_type: Option<String>,
    pub payload_preview: String,
}

pub fn project_trigger_event_preview(
    trigger_type: &str,
    payload_json: Option<&str>,
) -> TriggerEventPreview {
    let Some(raw) = payload_json else {
        return TriggerEventPreview {
            provider: None,
            event_type: None,
            payload_preview: "{}".to_owned(),
        };
    };
    let parsed: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => {
            return TriggerEventPreview {
                provider: None,
                event_type: None,
                payload_preview: "{}".to_owned(),
            };
        }
    };
    let Some(event) = parsed.get("event").and_then(Value::as_object) else {
        return TriggerEventPreview {
            provider: None,
            event_type: None,
            payload_preview: "{}".to_owned(),
        };
    };

    let provider = event
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            if trigger_type == "pagerduty_incident" {
                Some("pagerduty".to_owned())
            } else {
                None
            }
        });

    let event_type = event
        .get("eventType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            event
                .get("eventName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    let redacted = redact_sensitive_keys(&Value::Object(event.clone()));
    let encoded = serde_json::to_string(&redacted).unwrap_or_else(|_| "{}".to_owned());
    let payload_preview = truncate_utf8_preview(&encoded, TRIGGER_PAYLOAD_PREVIEW_MAX_BYTES);

    TriggerEventPreview {
        provider,
        event_type,
        payload_preview,
    }
}

pub fn strong_etag(body: &[u8]) -> String {
    let sum = Sha256::digest(body);
    format!("\"{}\"", URL_SAFE_NO_PAD.encode(&sum[..12]))
}

pub fn negotiate_encoding<'a>(accept_encoding: &str, offered: &[&'a str]) -> Option<&'a str> {
    if accept_encoding.is_empty() {
        return None;
    }
    let mut weights: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    for part in accept_encoding.split(',') {
        let trimmed = part.trim();
        let (coding_raw, params) = match trimmed.split_once(';') {
            Some((c, p)) => (c, p),
            None => (trimmed, ""),
        };
        let coding = coding_raw.trim().to_ascii_lowercase();
        if coding.is_empty() {
            continue;
        }
        let mut weight = 1.0_f64;
        if let Some((name, val)) = params.trim().split_once('=')
            && name.trim().eq_ignore_ascii_case("q")
        {
            match val.trim().parse::<f64>() {
                Ok(parsed) if (0.0..=1.0).contains(&parsed) => weight = parsed,
                _ => continue,
            }
        }
        weights.insert(coding, weight);
    }
    let mut best: Option<&'a str> = None;
    let mut best_weight = 0.0_f64;
    for &coding in offered {
        let weight = weights
            .get(coding)
            .copied()
            .or_else(|| weights.get("*").copied())
            .unwrap_or(0.0);
        if weight > best_weight {
            best = Some(coding);
            best_weight = weight;
        }
    }
    best
}

// Mirrors net/http's checkIfNoneMatch: matches "*" or any comma-separated tag
// comparing opaque strong/weak tags per RFC 7232 §3.2.
pub fn etag_matches_if_none_match(if_none_match: &str, current_etag: &str) -> bool {
    let cur = strip_weak_prefix(current_etag.trim());
    for raw in if_none_match.split(',') {
        let token = raw.trim();
        if token == "*" {
            return true;
        }
        if strip_weak_prefix(token) == cur {
            return true;
        }
    }
    false
}

fn strip_weak_prefix(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn queue_warn_seconds_clamps_and_falls_back() {
        let empty = |_: &str| None;
        assert_eq!(resolve_queue_lag_warn_seconds(&empty), 60);
        assert_eq!(resolve_maintenance_queue_lag_warn_seconds(&empty), 300);

        let valid = |_: &str| Some("120".to_owned());
        assert_eq!(resolve_queue_lag_warn_seconds(&valid), 120);

        let too_high = |_: &str| Some("90000".to_owned());
        assert_eq!(resolve_queue_lag_warn_seconds(&too_high), 60);

        let zero = |_: &str| Some("0".to_owned());
        assert_eq!(resolve_queue_lag_warn_seconds(&zero), 60);
    }

    #[test]
    fn close_reason_validation_contract() {
        assert_eq!(validate_close_reason(None), Ok(None));
        assert_eq!(validate_close_reason(Some(&Value::Null)), Ok(None));
        assert_eq!(
            validate_close_reason(Some(&json!("  duplicate invoice\nline 2\t "))),
            Ok(Some("duplicate invoice\nline 2".to_owned()))
        );
        assert_eq!(
            validate_close_reason(Some(&json!("   "))),
            Err(CloseReasonError::Invalid)
        );
        assert_eq!(
            validate_close_reason(Some(&json!(42))),
            Err(CloseReasonError::Invalid)
        );
        assert_eq!(
            validate_close_reason(Some(&json!("bad\x07bell"))),
            Err(CloseReasonError::Invalid)
        );
        let long = "a".repeat(281);
        assert_eq!(
            validate_close_reason(Some(&json!(long))),
            Err(CloseReasonError::Invalid)
        );
    }

    #[test]
    fn bulk_dlq_ids_validation_contract() {
        assert_eq!(validate_bulk_dlq_ids(None), Err(BulkDlqIdsError::Required));
        assert_eq!(
            validate_bulk_dlq_ids(Some(&[])),
            Err(BulkDlqIdsError::Required)
        );
        let too_many: Vec<Value> = (0..101).map(|i| json!(format!("id-{i}"))).collect();
        assert_eq!(
            validate_bulk_dlq_ids(Some(&too_many)),
            Err(BulkDlqIdsError::CapExceeded)
        );
        assert_eq!(
            validate_bulk_dlq_ids(Some(&[json!("ok"), json!("")])),
            Err(BulkDlqIdsError::InvalidEntries)
        );
        assert_eq!(
            validate_bulk_dlq_ids(Some(&[json!("ok"), json!(123)])),
            Err(BulkDlqIdsError::InvalidEntries)
        );
        assert_eq!(
            validate_bulk_dlq_ids(Some(&[json!("dlq-1"), json!("dlq-2")])),
            Ok(vec!["dlq-1".to_owned(), "dlq-2".to_owned()])
        );
    }

    #[test]
    fn trigger_event_preview_redacts_and_truncates_utf8() {
        let payload = json!({
            "event": {
                "provider": "stripe",
                "eventType": "invoice.payment_failed",
                "apiKey": "sk_live_secret",
                "nested": {"authorization": "Bearer xyz", "tokens": 42}
            }
        })
        .to_string();
        let preview = project_trigger_event_preview("webhook", Some(&payload));
        assert_eq!(preview.provider.as_deref(), Some("stripe"));
        assert_eq!(
            preview.event_type.as_deref(),
            Some("invoice.payment_failed")
        );
        assert!(
            preview
                .payload_preview
                .contains("\"apiKey\":\"[redacted]\"")
        );
        assert!(
            preview
                .payload_preview
                .contains("\"authorization\":\"[redacted]\"")
        );
        assert!(preview.payload_preview.contains("\"tokens\":42"));

        let pd = project_trigger_event_preview(
            "pagerduty_incident",
            Some(r#"{"event":{"eventName":"incident.triggered"}}"#),
        );
        assert_eq!(pd.provider.as_deref(), Some("pagerduty"));
        assert_eq!(pd.event_type.as_deref(), Some("incident.triggered"));

        let utf8 = format!("{}ééé", "a".repeat(508));
        let truncated = truncate_utf8_preview(&utf8, 512);
        assert!(truncated.len() <= 512);
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn encoding_negotiation_and_etag() {
        assert_eq!(
            negotiate_encoding("gzip, deflate, br", &["gzip"]),
            Some("gzip")
        );
        assert_eq!(negotiate_encoding("gzip;q=0", &["gzip"]), None);
        assert_eq!(negotiate_encoding("*;q=0.5", &["gzip"]), Some("gzip"));
        let tag = strong_etag(b"hello");
        assert!(tag.starts_with('"') && tag.ends_with('"'));
        assert!(etag_matches_if_none_match(&tag, &tag));
        assert!(etag_matches_if_none_match("*", &tag));
        assert!(etag_matches_if_none_match(&format!("W/{tag}"), &tag));
        assert!(!etag_matches_if_none_match("\"other\"", &tag));
    }
}
