use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::wire::format_rfc3339_nano_go;

pub const RECOVERY_ITEM_COMMENT_BODY_MAX: usize = 4_000;
pub const RECOVERY_QUEUE_PAGE_DEFAULT: i64 = 50;
pub const RECOVERY_QUEUE_PAGE_MAX: i64 = 100;

pub fn is_valid_dlq_status(status: &str) -> bool {
    matches!(status, "open" | "replayed" | "resolved")
}

pub fn is_valid_severity(severity: &str) -> bool {
    matches!(severity, "p1" | "p2" | "p3" | "p4")
}

pub fn is_valid_queue_sort(sort: &str) -> bool {
    matches!(sort, "newest" | "oldest" | "severity" | "sla")
}

pub fn is_valid_handoff_destination(dest: &str) -> bool {
    matches!(dest, "slack" | "linear" | "github" | "webhook")
}

pub fn is_operator_resolution_reason(reason: &str) -> bool {
    matches!(
        reason,
        "fixed_by_patch" | "rolled_back" | "upstream_fixed" | "accepted_loss" | "not_a_bug"
    )
}

pub fn escalate_severity(severity: &str) -> &'static str {
    match severity {
        "p4" => "p3",
        "p3" => "p2",
        _ => "p1",
    }
}

pub fn allowed_pre_states(action: &str) -> Option<(&'static [&'static str], &'static str)> {
    match action {
        "acknowledge" => Some((&["open", "reopened"], "acknowledged")),
        "in_progress" => Some((&["acknowledged", "waiting_external"], "in_progress")),
        "waiting_external" => Some((&["acknowledged", "in_progress"], "waiting_external")),
        "resolve" => Some((
            &[
                "open",
                "acknowledged",
                "in_progress",
                "waiting_external",
                "reopened",
            ],
            "resolved",
        )),
        "reopen" => Some((&["resolved"], "reopened")),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct QueueCursor {
    pub created_at: DateTime<Utc>,
    pub id: String,
    pub key: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct QueueCursorWire {
    s: String,
    c: String,
    i: String,
    k: Option<String>,
}

pub fn encode_queue_cursor(
    sort: &str,
    created_at: DateTime<Utc>,
    id: &str,
    severity_key: Option<&str>,
    sla_key: Option<DateTime<Utc>>,
) -> String {
    let key = match sort {
        "severity" => severity_key.map(ToOwned::to_owned),
        "sla" => sla_key.map(format_rfc3339_nano_go),
        _ => None,
    };
    let wire = QueueCursorWire {
        s: sort.to_owned(),
        c: format_rfc3339_nano_go(created_at),
        i: id.to_owned(),
        k: key,
    };
    let payload = serde_json::to_vec(&wire).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(payload)
}

pub fn decode_queue_cursor(raw: &str, expected_sort: &str) -> Option<QueueCursor> {
    if raw.is_empty() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw)
        .or_else(|_| URL_SAFE.decode(raw))
        .ok()?;
    let wire: QueueCursorWire = serde_json::from_slice(&decoded).ok()?;
    if wire.s != expected_sort || wire.i.is_empty() {
        return None;
    }
    let created_at = DateTime::parse_from_rfc3339(&wire.c)
        .ok()?
        .with_timezone(&Utc);
    if expected_sort == "sla"
        && let Some(ref k) = wire.k
        && DateTime::parse_from_rfc3339(k).is_err()
    {
        return None;
    }
    Some(QueueCursor {
        created_at,
        id: wire.i,
        key: wire.k,
    })
}

pub fn parse_day_range(day: &str) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    if day.len() != 10 {
        return None;
    }
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let start = Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0)?);
    Some((start, start + Duration::hours(24)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_cursor_roundtrips_and_rejects_mismatched_sort() {
        let ts = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let encoded = encode_queue_cursor("severity", ts, "dl-1", Some("p2"), None);
        let decoded = decode_queue_cursor(&encoded, "severity").unwrap();
        assert_eq!(decoded.id, "dl-1");
        assert_eq!(decoded.key.as_deref(), Some("p2"));
        assert!(decode_queue_cursor(&encoded, "newest").is_none());
    }

    #[test]
    fn severity_escalation_caps_at_p1() {
        assert_eq!(escalate_severity("p4"), "p3");
        assert_eq!(escalate_severity("p3"), "p2");
        assert_eq!(escalate_severity("p2"), "p1");
        assert_eq!(escalate_severity("p1"), "p1");
    }
}
