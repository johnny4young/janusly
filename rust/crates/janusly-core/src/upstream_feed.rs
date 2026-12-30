use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

pub const MIN_CHECK_INTERVAL_SECONDS: i32 = 30;
pub const MAX_CHECK_INTERVAL_SECONDS: i32 = 3600;
pub const DEFAULT_CHECK_INTERVAL_SECONDS: i32 = 60;
pub const MAX_EXPECTED_COMPONENTS: usize = 50;
pub const MIN_FAILURE_THRESHOLD: i32 = 1;
pub const MAX_FAILURE_THRESHOLD: i32 = 20;
pub const DEFAULT_FAILURE_THRESHOLD: i32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComponentStatus {
    pub name: String,
    pub status: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseResult {
    pub ok: bool,
    pub status: &'static str,
    pub degraded: bool,
    pub components: Vec<ComponentStatus>,
    pub reason: &'static str,
}

pub fn is_valid_kind(kind: &str) -> bool {
    matches!(
        kind,
        "statuspage_io" | "atlassian_statuspage" | "http_probe" | "custom_feed"
    )
}

pub fn map_statuspage_status(raw: Option<&Value>) -> &'static str {
    let Some(s) = raw.and_then(Value::as_str) else {
        return "unknown";
    };
    match s.trim().to_ascii_lowercase().as_str() {
        "operational" | "none" => "operational",
        "degraded_performance" | "minor" => "degraded_performance",
        "partial_outage" => "partial_outage",
        "major_outage" | "major" | "critical" => "major_outage",
        "under_maintenance" | "maintenance" => "under_maintenance",
        _ => "unknown",
    }
}

pub fn is_degraded_status(status: &str) -> bool {
    matches!(
        status,
        "degraded_performance" | "partial_outage" | "major_outage"
    )
}

fn severity(status: &str) -> u8 {
    match status {
        "operational" => 0,
        "under_maintenance" => 1,
        "unknown" => 2,
        "degraded_performance" => 3,
        "partial_outage" => 4,
        "major_outage" => 5,
        _ => 0,
    }
}

fn worse(a: &'static str, b: &'static str) -> &'static str {
    if severity(a) >= severity(b) { a } else { b }
}

pub fn fail_open(reason: &'static str) -> ParseResult {
    ParseResult {
        ok: false,
        status: "",
        degraded: false,
        components: Vec::new(),
        reason,
    }
}

fn parse_statuspage_feed(document: Option<&Value>, expected_components: &[String]) -> ParseResult {
    let Some(obj) = document.and_then(Value::as_object) else {
        return fail_open("unparseable");
    };
    if !expected_components.is_empty() {
        let Some(raw_components) = obj.get("components").and_then(Value::as_array) else {
            return fail_open("unparseable");
        };
        let mut by_lower: HashMap<String, &'static str> = HashMap::new();
        for item in raw_components {
            let Some(comp) = item.as_object() else {
                continue;
            };
            let Some(name) = comp.get("name").and_then(Value::as_str) else {
                continue;
            };
            by_lower.insert(
                name.trim().to_ascii_lowercase(),
                map_statuspage_status(comp.get("status")),
            );
        }
        let mut components = Vec::with_capacity(expected_components.len());
        let mut overall = "operational";
        for wanted in expected_components {
            let key = wanted.trim().to_ascii_lowercase();
            let Some(&found) = by_lower.get(&key) else {
                return fail_open("component_not_found");
            };
            components.push(ComponentStatus {
                name: wanted.clone(),
                status: found,
            });
            overall = worse(overall, found);
        }
        return ParseResult {
            ok: true,
            status: overall,
            degraded: is_degraded_status(overall),
            components,
            reason: "",
        };
    }

    let Some(status_block) = obj.get("status").and_then(Value::as_object) else {
        return fail_open("no_status");
    };
    let Some(indicator) = status_block.get("indicator") else {
        return fail_open("no_status");
    };
    let mapped = map_statuspage_status(Some(indicator));
    ParseResult {
        ok: true,
        status: mapped,
        degraded: is_degraded_status(mapped),
        components: Vec::new(),
        reason: "",
    }
}

fn parse_custom_feed(document: Option<&Value>) -> ParseResult {
    let Some(obj) = document.and_then(Value::as_object) else {
        return fail_open("unparseable");
    };
    let Some(raw) = obj.get("status") else {
        return fail_open("no_status");
    };
    let mapped = map_statuspage_status(Some(raw));
    if mapped == "unknown" {
        return fail_open("no_status");
    }
    ParseResult {
        ok: true,
        status: mapped,
        degraded: is_degraded_status(mapped),
        components: Vec::new(),
        reason: "",
    }
}

fn parse_http_probe(status_code: u16) -> ParseResult {
    if (200..300).contains(&status_code) {
        ParseResult {
            ok: true,
            status: "operational",
            degraded: false,
            components: Vec::new(),
            reason: "",
        }
    } else {
        ParseResult {
            ok: true,
            status: "major_outage",
            degraded: true,
            components: Vec::new(),
            reason: "",
        }
    }
}

pub fn parse_feed(
    kind: &str,
    expected_components: &[String],
    document: Option<&Value>,
    status_code: u16,
) -> ParseResult {
    match kind {
        "statuspage_io" | "atlassian_statuspage" => {
            parse_statuspage_feed(document, expected_components)
        }
        "custom_feed" => parse_custom_feed(document),
        "http_probe" => parse_http_probe(status_code),
        _ => fail_open("unsupported_kind"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_statuspage_components_and_fails_open_on_missing_component() {
        let doc = serde_json::json!({
            "components": [
                {"name": "API", "status": "operational"},
                {"name": "Webhooks", "status": "partial_outage"}
            ]
        });
        let res = parse_feed(
            "statuspage_io",
            &["api".to_owned(), "Webhooks".to_owned()],
            Some(&doc),
            200,
        );
        assert!(res.ok);
        assert_eq!(res.status, "partial_outage");
        assert!(res.degraded);
        assert_eq!(res.components.len(), 2);

        let missing = parse_feed(
            "statuspage_io",
            &["Nonexistent".to_owned()],
            Some(&doc),
            200,
        );
        assert!(!missing.ok);
        assert_eq!(missing.reason, "component_not_found");
    }

    #[test]
    fn parses_custom_feed_and_http_probe() {
        let ok_doc = serde_json::json!({"status": "operational"});
        let res = parse_feed("custom_feed", &[], Some(&ok_doc), 200);
        assert!(res.ok && !res.degraded && res.status == "operational");

        let probe_ok = parse_feed("http_probe", &[], None, 204);
        assert!(probe_ok.ok && !probe_ok.degraded);

        let probe_fail = parse_feed("http_probe", &[], None, 503);
        assert!(probe_fail.ok && probe_fail.degraded && probe_fail.status == "major_outage");
    }
}
