use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::grammar::{get_by_path, is_sensitive_key, js_string_num};
use crate::webhooksig::{Posture, has_sha256_candidate, parse_header, verify};
use crate::wire::format_rfc3339_nano;

pub const TRIGGER_DEFAULT_RATE_LIMIT_PER_MIN: i32 = 60;
pub const TRIGGER_RATE_LIMIT_MAX_PER_MIN: i32 = 10_000;
pub const TRIGGER_DEFAULT_DEDUPE_WINDOW_SEC: i32 = 3600;
pub const TRIGGER_MIN_DEDUPE_WINDOW_SEC: i32 = 1;
pub const TRIGGER_MAX_DEDUPE_WINDOW_SEC: i32 = 2_592_000;
pub const TRIGGER_DEDUPE_KEY_EXPR_MAX_LEN: usize = 256;
pub const TRIGGER_DEDUPE_PATH_MAX_SEGMENTS: usize = 16;
pub const TRIGGER_DEDUPE_RESOLVED_KEY_MAX_BYTES: usize = 512;

pub const GENERIC_HMAC_REPLAY_WINDOW_SECONDS: i64 = 300;
const GENERIC_MAX_DEPTH: usize = 6;
const GENERIC_MAX_KEYS_PER_OBJECT: usize = 64;
const GENERIC_MAX_ITEMS_PER_ARRAY: usize = 50;
const GENERIC_MAX_STRING_BYTES: usize = 4096;
const GENERIC_MAX_PAYLOAD_JSON_BYTES: usize = 64 * 1024;

pub const SLACK_SIGNATURE_MAX_AGE_SECONDS: i64 = 5 * 60;
pub const SLACK_ACTION_RECOVERY_ACKNOWLEDGE: &str = "janusly_recovery_acknowledge";
pub const SLACK_ACTION_RECOVERY_ASSIGN_TO_ME: &str = "janusly_recovery_assign_to_me";
pub const SLACK_ACTION_RECOVERY_OPEN: &str = "janusly_recovery_open";
pub const SLACK_ACTION_TOOL_APPROVAL_APPROVE: &str = "janusly_tool_approval_approve";
pub const SLACK_ACTION_TOOL_APPROVAL_DENY: &str = "janusly_tool_approval_deny";
pub const SLACK_ACTION_AGENT_GATE_APPROVE: &str = "janusly_agent_gate_approve";
pub const SLACK_ACTION_AGENT_GATE_DENY: &str = "janusly_agent_gate_deny";
pub const SLACK_ACTION_PUBLISH_APPROVE: &str = "janusly_publish_request_approve";
pub const SLACK_ACTION_PUBLISH_REJECT: &str = "janusly_publish_request_reject";
pub const SLACK_ACTION_NODE_APPROVAL_APPROVE: &str = "janusly_node_approval_approve";
pub const SLACK_ACTION_NODE_APPROVAL_REJECT: &str = "janusly_node_approval_reject";

static WEBHOOK_ENDPOINT_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+$").expect("valid regex"));
static WEBHOOK_EVENT_TYPE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+$").expect("valid regex"));
static EMAIL_ALIAS_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._+-]+$").expect("valid regex"));
static DEDUPE_PATH_SEGMENT_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]+$").expect("valid regex"));
static MULTI_REF_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^{}]+)\}\}").expect("valid regex"));
static SLACK_TS_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{1,12}$").expect("valid regex"));
static SLACK_SIG_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^v0=[a-f0-9]{64}$").expect("valid regex"));

/* --------------------- Trigger Config Validation -------------------------- */

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerDedupeConfig {
    pub key_expr: String,
    pub window_seconds: i32,
}

fn bounded_whole_number(v: Option<&Value>, min: i64, max: i64) -> Option<i64> {
    let val = v?;
    let n = if let Some(i) = val.as_i64() {
        i
    } else {
        let f = val.as_f64()?;
        if !f.is_finite() || f.fract() != 0.0 || f < (min as f64) || f > (max as f64) {
            return None;
        }
        f as i64
    };
    (min..=max).contains(&n).then_some(n)
}

pub fn resolve_trigger_rate_limit_per_min(raw: Option<&Value>) -> i32 {
    bounded_whole_number(raw, 1, i64::from(TRIGGER_RATE_LIMIT_MAX_PER_MIN))
        .map(|n| n as i32)
        .unwrap_or(TRIGGER_DEFAULT_RATE_LIMIT_PER_MIN)
}

pub fn resolve_webhook_provider(config: &Map<String, Value>) -> Result<String, String> {
    let Some(val) = config.get("provider") else {
        return Ok(String::new());
    };
    if val.is_null() {
        return Ok(String::new());
    }
    let Some(raw) = val.as_str() else {
        return Err("webhook_received.provider must be a string".to_owned());
    };
    if raw.is_empty() {
        return Ok(String::new());
    }
    let provider = raw.trim();
    if provider != raw {
        return Err(
            "webhook_received.provider must not have leading or trailing whitespace".to_owned(),
        );
    }
    if WebhookProviderKind::parse(provider).is_none() {
        return Err(format!(
            "webhook_received.provider {provider:?} is not supported"
        ));
    }
    Ok(provider.to_owned())
}

pub fn resolve_webhook_endpoint_key(config: &Map<String, Value>) -> Result<String, String> {
    let Some(val) = config.get("endpointKey") else {
        return Ok(String::new());
    };
    if val.is_null() {
        return Ok(String::new());
    }
    let Some(raw) = val.as_str() else {
        return Err("webhook_received.endpointKey must be a string".to_owned());
    };
    let key = raw.trim();
    if key.is_empty() {
        return Ok(String::new());
    }
    if key != raw {
        return Err(
            "webhook_received.endpointKey must not have leading or trailing whitespace".to_owned(),
        );
    }
    if key.len() > 128 {
        return Err("webhook_received.endpointKey must be at most 128 characters".to_owned());
    }
    if !WEBHOOK_ENDPOINT_KEY_PATTERN.is_match(key) {
        return Err(
            "webhook_received.endpointKey must use letters, numbers, dot, dash, or underscore"
                .to_owned(),
        );
    }
    Ok(key.to_owned())
}

pub fn resolve_webhook_allowed_events(config: &Map<String, Value>) -> Result<Vec<String>, String> {
    let Some(raw) = config.get("allowedEvents") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = raw.as_array() else {
        return Err("webhook_received.allowedEvents must be an array of strings".to_owned());
    };
    if arr.len() > 50 {
        return Err("webhook_received.allowedEvents must list at most 50 entries".to_owned());
    }
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(entry) = item.as_str() else {
            return Err(
                "webhook_received.allowedEvents entries must be non-empty strings".to_owned(),
            );
        };
        let trimmed = entry.trim();
        if trimmed.is_empty() || entry.len() > 128 {
            return Err(
                "webhook_received.allowedEvents entries must be non-empty strings".to_owned(),
            );
        }
        if entry != trimmed {
            return Err(
                "webhook_received.allowedEvents entries must not have leading or trailing whitespace"
                    .to_owned(),
            );
        }
        if !WEBHOOK_EVENT_TYPE_PATTERN.is_match(entry) {
            return Err("webhook_received.allowedEvents entries must use letters, numbers, dot, dash, or underscore".to_owned());
        }
        if !seen.insert(entry.to_ascii_lowercase()) {
            return Err("webhook_received.allowedEvents entries must be unique".to_owned());
        }
        out.push(entry.to_owned());
    }
    Ok(out)
}

fn validate_trigger_common(node_type: &str, config: &Map<String, Value>) -> Result<(), String> {
    if let Some(raw) = config.get("rateLimitPerMin")
        && bounded_whole_number(Some(raw), 1, i64::from(TRIGGER_RATE_LIMIT_MAX_PER_MIN)).is_none()
    {
        return Err(format!(
            "{node_type}.rateLimitPerMin must be an integer between 1 and {TRIGGER_RATE_LIMIT_MAX_PER_MIN}"
        ));
    }
    resolve_trigger_dedupe_config(node_type, config).map(|_| ())
}

pub fn validate_webhook_received_config(config: &Map<String, Value>) -> Result<(), String> {
    let provider = resolve_webhook_provider(config)?;
    let key = resolve_webhook_endpoint_key(config)?;
    if provider.is_empty() {
        if key.is_empty() {
            return Err("webhook_received.endpointKey is required".to_owned());
        }
        if let Some(raw) = config.get("webhookCredential")
            && !raw.is_null()
            && raw.as_str().is_none_or(|s| !s.trim().is_empty())
        {
            return Err("webhook_received.webhookCredential requires a signed provider".to_owned());
        }
        if let Some(raw) = config.get("allowedEvents")
            && !raw.is_null()
            && raw.as_array().is_none_or(|a| !a.is_empty())
        {
            return Err("webhook_received.allowedEvents requires a signed provider".to_owned());
        }
        return validate_trigger_common("webhook_received", config);
    }
    if !key.is_empty() {
        return Err(
            "webhook_received.endpointKey cannot be combined with a signed provider".to_owned(),
        );
    }
    let raw_cred = config
        .get("webhookCredential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cred = raw_cred.trim();
    if cred.is_empty() || cred.len() > 200 {
        return Err(format!(
            "webhook_received.webhookCredential is required for provider {provider:?}"
        ));
    }
    if cred != raw_cred {
        return Err(
            "webhook_received.webhookCredential must not have leading or trailing whitespace"
                .to_owned(),
        );
    }
    resolve_webhook_allowed_events(config)?;
    validate_trigger_common("webhook_received", config)
}

pub fn validate_email_received_config(config: &Map<String, Value>) -> Result<(), String> {
    let raw = config.get("aliasKey").and_then(Value::as_str).unwrap_or("");
    let alias_key = raw.trim();
    if alias_key.is_empty() || alias_key.len() > 128 || !EMAIL_ALIAS_KEY_PATTERN.is_match(alias_key)
    {
        return Err("email_received.aliasKey must be a valid email local-part".to_owned());
    }
    if alias_key != raw {
        return Err(
            "email_received.aliasKey must not have leading or trailing whitespace".to_owned(),
        );
    }
    if let Some(raw_dkim) = config.get("dkimRequired")
        && !raw_dkim.is_boolean()
    {
        return Err("email_received.dkimRequired must be a boolean".to_owned());
    }
    if let Some(raw_domains) = config.get("fromDomains") {
        let Some(domains) = raw_domains.as_array() else {
            return Err("email_received.fromDomains must list at most 50 domains".to_owned());
        };
        if domains.len() > 50 {
            return Err("email_received.fromDomains must list at most 50 domains".to_owned());
        }
        let mut seen = HashSet::new();
        for item in domains {
            let Some(domain) = item.as_str() else {
                return Err(
                    "email_received.fromDomains entries must be non-empty strings".to_owned(),
                );
            };
            let trimmed = domain.trim();
            if trimmed.is_empty() {
                return Err(
                    "email_received.fromDomains entries must be non-empty strings".to_owned(),
                );
            }
            if domain != trimmed {
                return Err(
                    "email_received.fromDomains entries must not have leading or trailing whitespace"
                        .to_owned(),
                );
            }
            if !seen.insert(domain.to_ascii_lowercase()) {
                return Err("email_received.fromDomains entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("email_received", config)
}

pub fn validate_pagerduty_incident_config(config: &Map<String, Value>) -> Result<(), String> {
    let raw = config
        .get("webhookCredential")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cred = raw.trim();
    if cred.is_empty() || cred.len() > 200 {
        return Err("pagerduty_incident.webhookCredential is required".to_owned());
    }
    if cred != raw {
        return Err(
            "pagerduty_incident.webhookCredential must not have leading or trailing whitespace"
                .to_owned(),
        );
    }
    validate_trigger_common("pagerduty_incident", config)
}

pub fn validate_file_dropped_config(config: &Map<String, Value>) -> Result<(), String> {
    let bucket = config.get("bucket").and_then(Value::as_str).unwrap_or("");
    if bucket.trim().is_empty() || bucket.len() > 256 {
        return Err("file_dropped.bucket is required".to_owned());
    }
    if bucket != bucket.trim() {
        return Err("file_dropped.bucket must not have leading or trailing whitespace".to_owned());
    }
    if let Some(raw_prefix) = config.get("prefix")
        && raw_prefix.as_str().is_none_or(|p| p.len() > 1024)
    {
        return Err("file_dropped.prefix must be a string of at most 1024 characters".to_owned());
    }
    if let Some(raw_exts) = config.get("extensions") {
        let Some(exts) = raw_exts.as_array() else {
            return Err("file_dropped.extensions must list at most 50 entries".to_owned());
        };
        if exts.len() > 50 {
            return Err("file_dropped.extensions must list at most 50 entries".to_owned());
        }
        let mut seen = HashSet::new();
        for item in exts {
            let Some(ext) = item.as_str() else {
                return Err(
                    "file_dropped.extensions entries must be short non-empty strings".to_owned(),
                );
            };
            let trimmed = ext.trim();
            if trimmed.is_empty() || ext.len() > 32 {
                return Err(
                    "file_dropped.extensions entries must be short non-empty strings".to_owned(),
                );
            }
            if ext != trimmed || ext.starts_with('.') {
                return Err("file_dropped.extensions entries must be canonical suffixes without whitespace or a leading dot".to_owned());
            }
            if !seen.insert(ext.to_ascii_lowercase()) {
                return Err("file_dropped.extensions entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("file_dropped", config)
}

pub fn validate_mcp_server_event_config(config: &Map<String, Value>) -> Result<(), String> {
    let alias = config
        .get("connectionAlias")
        .and_then(Value::as_str)
        .unwrap_or("");
    if alias.trim().is_empty() || alias.len() > 128 {
        return Err("mcp_server_event.connectionAlias is required".to_owned());
    }
    if alias != alias.trim() {
        return Err(
            "mcp_server_event.connectionAlias must not have leading or trailing whitespace"
                .to_owned(),
        );
    }
    let resource_uri = config
        .get("resourceUri")
        .and_then(Value::as_str)
        .unwrap_or("");
    if resource_uri.trim().is_empty() || resource_uri.len() > 2048 {
        return Err("mcp_server_event.resourceUri is required".to_owned());
    }
    if resource_uri != resource_uri.trim() {
        return Err(
            "mcp_server_event.resourceUri must not have leading or trailing whitespace".to_owned(),
        );
    }
    if let Some(raw_types) = config.get("eventTypes") {
        let Some(types) = raw_types.as_array() else {
            return Err("mcp_server_event.eventTypes must list at most 20 entries".to_owned());
        };
        if types.len() > 20 {
            return Err("mcp_server_event.eventTypes must list at most 20 entries".to_owned());
        }
        let mut seen = HashSet::new();
        for item in types {
            let Some(ev) = item.as_str() else {
                return Err(
                    "mcp_server_event.eventTypes entries must be non-empty strings".to_owned(),
                );
            };
            let trimmed = ev.trim();
            if trimmed.is_empty() || ev.len() > 128 {
                return Err(
                    "mcp_server_event.eventTypes entries must be non-empty strings".to_owned(),
                );
            }
            if ev != trimmed {
                return Err(
                    "mcp_server_event.eventTypes entries must not have leading or trailing whitespace"
                        .to_owned(),
                );
            }
            if !seen.insert(ev.to_owned()) {
                return Err("mcp_server_event.eventTypes entries must be unique".to_owned());
            }
        }
    }
    validate_trigger_common("mcp_server_event", config)
}

fn validate_dedupe_path(node_type: &str, path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err(format!(
            "{node_type}.dedupeKeyExpr contains an empty path reference"
        ));
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.len() > TRIGGER_DEDUPE_PATH_MAX_SEGMENTS {
        return Err(format!(
            "{node_type}.dedupeKeyExpr path exceeds maximum depth of {TRIGGER_DEDUPE_PATH_MAX_SEGMENTS}"
        ));
    }
    let root = segments[0].to_ascii_lowercase();
    if root == "secret" || root == "env" {
        return Err(format!(
            "{node_type}.dedupeKeyExpr cannot reference secret or env values"
        ));
    }
    for seg in segments {
        if seg.is_empty() || !DEDUPE_PATH_SEGMENT_PATTERN.is_match(seg) {
            return Err(format!(
                "{node_type}.dedupeKeyExpr contains invalid path segment {seg:?}"
            ));
        }
        let lower = seg.to_ascii_lowercase();
        if matches!(lower.as_str(), "__proto__" | "constructor" | "prototype") {
            return Err(format!(
                "{node_type}.dedupeKeyExpr cannot reference reserved key {seg:?}"
            ));
        }
        if is_sensitive_key(seg) {
            return Err(format!(
                "{node_type}.dedupeKeyExpr cannot reference sensitive key {seg:?}"
            ));
        }
    }
    Ok(())
}

fn validate_dedupe_key_expr(node_type: &str, expr: &str) -> Result<(), String> {
    if expr.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!(
            "{node_type}.dedupeKeyExpr must not contain control characters"
        ));
    }
    if !expr.contains("{{") && !expr.contains("}}") {
        return validate_dedupe_path(node_type, expr);
    }
    let mut rest = expr;
    let mut ref_count = 0usize;
    while !rest.is_empty() {
        let open_idx = rest.find("{{");
        let close_idx = rest.find("}}");
        if let Some(c) = close_idx
            && open_idx.is_none_or(|o| c < o)
        {
            return Err(format!(
                "{node_type}.dedupeKeyExpr has unbalanced template braces"
            ));
        }
        let Some(o) = open_idx else {
            break;
        };
        let after_open = &rest[o + 2..];
        let Some((inner, after_close)) = after_open.split_once("}}") else {
            return Err(format!(
                "{node_type}.dedupeKeyExpr has unbalanced template braces"
            ));
        };
        if inner.contains("{{") {
            return Err(format!(
                "{node_type}.dedupeKeyExpr has unbalanced template braces"
            ));
        }
        validate_dedupe_path(node_type, inner.trim())?;
        ref_count += 1;
        rest = after_close;
    }
    if ref_count == 0 {
        return Err(format!(
            "{node_type}.dedupeKeyExpr must contain a valid template or dotted path"
        ));
    }
    Ok(())
}

pub fn resolve_trigger_dedupe_config(
    node_type: &str,
    config: &Map<String, Value>,
) -> Result<TriggerDedupeConfig, String> {
    let mut expr = String::new();
    if let Some(raw_expr) = config.get("dedupeKeyExpr")
        && !raw_expr.is_null()
    {
        let Some(s) = raw_expr.as_str() else {
            return Err(format!("{node_type}.dedupeKeyExpr must be a string"));
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(format!(
                "{node_type}.dedupeKeyExpr must be a non-empty string"
            ));
        }
        if s != trimmed {
            return Err(format!(
                "{node_type}.dedupeKeyExpr must not have leading or trailing whitespace"
            ));
        }
        if s.len() > TRIGGER_DEDUPE_KEY_EXPR_MAX_LEN {
            return Err(format!(
                "{node_type}.dedupeKeyExpr must be at most {TRIGGER_DEDUPE_KEY_EXPR_MAX_LEN} characters"
            ));
        }
        validate_dedupe_key_expr(node_type, s)?;
        expr = s.to_owned();
    }

    if let Some(raw_win) = config.get("dedupeWindowSeconds")
        && !raw_win.is_null()
    {
        if expr.is_empty() {
            return Err(format!(
                "{node_type}.dedupeWindowSeconds requires dedupeKeyExpr"
            ));
        }
        let Some(win) = bounded_whole_number(
            Some(raw_win),
            i64::from(TRIGGER_MIN_DEDUPE_WINDOW_SEC),
            i64::from(TRIGGER_MAX_DEDUPE_WINDOW_SEC),
        ) else {
            return Err(format!(
                "{node_type}.dedupeWindowSeconds must be an integer between {TRIGGER_MIN_DEDUPE_WINDOW_SEC} and {TRIGGER_MAX_DEDUPE_WINDOW_SEC}"
            ));
        };
        return Ok(TriggerDedupeConfig {
            key_expr: expr,
            window_seconds: win as i32,
        });
    }

    if expr.is_empty() {
        Ok(TriggerDedupeConfig::default())
    } else {
        Ok(TriggerDedupeConfig {
            key_expr: expr,
            window_seconds: TRIGGER_DEFAULT_DEDUPE_WINDOW_SEC,
        })
    }
}

/* --------------------- Trigger Dedupe Key Evaluation ---------------------- */

fn scalar_dedupe_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        Value::Number(n) => {
            let f = n.as_f64()?;
            if !f.is_finite() {
                return None;
            }
            Some(js_string_num(f))
        }
        _ => None,
    }
}

pub fn evaluate_trigger_dedupe_key(
    expr: &str,
    event_payload: &Map<String, Value>,
    max_key_bytes: usize,
) -> Option<String> {
    let expr = expr.trim();
    if expr.is_empty() || max_key_bytes == 0 {
        return None;
    }
    let normalized = Value::Object(event_payload.clone());
    let mut scope_map = event_payload.clone();
    scope_map.insert("trigger".to_owned(), normalized.clone());
    scope_map.entry("event".to_owned()).or_insert(normalized);
    let scope = Value::Object(scope_map);

    let resolved = if expr.contains("{{") {
        let mut rendered = String::with_capacity(expr.len());
        let mut last = 0usize;
        for caps in MULTI_REF_PATTERN.captures_iter(expr) {
            let m = caps.get(0)?;
            rendered.push_str(&expr[last..m.start()]);
            let path = caps.get(1)?.as_str().trim();
            let part = get_by_path(&scope, path)?;
            let text = scalar_dedupe_string(part)?;
            if text.trim().is_empty() {
                return None;
            }
            rendered.push_str(&text);
            last = m.end();
        }
        rendered.push_str(&expr[last..]);
        rendered
    } else {
        let val = get_by_path(&scope, expr)?;
        scalar_dedupe_string(val)?
    };

    let trimmed = resolved.trim();
    if trimmed.is_empty() || trimmed.len() > max_key_bytes {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn resource_dedupe_hash(org_id: &str, workflow_id: &str, node_id: &str, key: &str) -> String {
    let joined = [org_id, workflow_id, node_id, key].join("\x00");
    hex::encode(Sha256::digest(joined.as_bytes()))
}

/* --------------------- Inbound Webhook Providers -------------------------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookProviderKind {
    GitHub,
    GenericHmac,
}

#[derive(Debug, Clone)]
pub struct NormalizedWebhookEvent {
    pub event_id: String,
    pub event_type: String,
    pub occurred_at: String,
    pub payload: Map<String, Value>,
}

pub fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut cut = max_bytes;
    while cut > 0 && !value.is_char_boundary(cut) {
        cut -= 1;
    }
    &value[..cut]
}

fn is_safe_token(value: &str, max_len: usize) -> bool {
    !value.is_empty() && value.len() <= max_len && value.bytes().all(|c| (0x21..=0x7e).contains(&c))
}

pub fn event_matches_allowed(event_type: &str, allowed: &[String]) -> bool {
    let event_type = event_type.trim();
    if event_type.is_empty() {
        return false;
    }
    let base = event_type.split('.').next().unwrap_or(event_type);
    allowed.iter().any(|entry| {
        let entry = entry.trim();
        !entry.is_empty()
            && (entry.eq_ignore_ascii_case(event_type) || entry.eq_ignore_ascii_case(base))
    })
}

fn single_header_val<'a>(headers: &'a [(String, String)], key: &str) -> (Option<&'a str>, bool) {
    let mut found: Option<&'a str> = None;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case(key) {
            if found.is_some() {
                return (None, false);
            }
            found = Some(v.trim());
        }
    }
    (found, true)
}

fn parse_single_sha256_signature(header: &str) -> Option<String> {
    let trimmed = header.trim();
    if trimmed.is_empty() || trimmed.contains(',') {
        return None;
    }
    let hex_sig = trimmed.strip_prefix("sha256=")?;
    if hex_sig.len() != 64 {
        return None;
    }
    Some(hex_sig.to_ascii_lowercase())
}

fn precheck_sha256_header(headers: &[(String, String)], name: &str) -> bool {
    let (Some(sig_header), true) = single_header_val(headers, name) else {
        return false;
    };
    parse_single_sha256_signature(sig_header).is_some()
}

fn verify_sha256_header(
    headers: &[(String, String)],
    name: &str,
    raw_body: &str,
    secret: &str,
) -> bool {
    if raw_body.is_empty() || secret.trim().is_empty() {
        return false;
    }
    let (Some(sig_header), true) = single_header_val(headers, name) else {
        return false;
    };
    let Some(candidate) = parse_single_sha256_signature(sig_header) else {
        return false;
    };
    let posture = Posture {
        compose: &|_, body| body.to_owned(),
        tolerance_seconds: 0,
        timestamp_millis: false,
        asymmetric_skew_reasons: false,
    };
    verify("", &[candidate], raw_body, secret, 0, &posture).is_ok()
}

fn signed_digest_id(parts: &[&str]) -> String {
    let joined = parts.join("\x00");
    format!("sha256:{}", hex::encode(Sha256::digest(joined.as_bytes())))
}

pub fn inbound_webhook_dedupe_key(
    provider_name: &str,
    workflow_id: &str,
    node_id: &str,
    provider_event_id: &str,
) -> String {
    let joined = [provider_name, workflow_id, node_id, provider_event_id].join("\x00");
    format!("inbound:{}", hex::encode(Sha256::digest(joined.as_bytes())))
}

pub fn inbound_webhook_trigger_event_id(
    org_id: &str,
    provider_name: &str,
    workflow_id: &str,
    node_id: &str,
    provider_event_id: &str,
) -> String {
    let joined = [
        org_id,
        provider_name,
        workflow_id,
        node_id,
        provider_event_id,
    ]
    .join("\x00");
    format!("inbound_{}", hex::encode(Sha256::digest(joined.as_bytes())))
}

impl WebhookProviderKind {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim() {
            "github" => Some(Self::GitHub),
            "generic_hmac" => Some(Self::GenericHmac),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GenericHmac => "generic_hmac",
        }
    }

    pub const fn credential_kind(self) -> &'static str {
        match self {
            Self::GitHub => "github_webhook_secret",
            Self::GenericHmac => "webhook_secret",
        }
    }

    pub fn ignored_by_default(self, event_type: &str) -> bool {
        matches!(self, Self::GitHub) && event_type.trim().eq_ignore_ascii_case("ping")
    }

    pub fn precheck(self, headers: &[(String, String)]) -> bool {
        match self {
            Self::GitHub => precheck_sha256_header(headers, "X-Hub-Signature-256"),
            Self::GenericHmac => {
                let (present, ok) = single_header_val(headers, "X-Janusly-Signature");
                if !ok {
                    return false;
                }
                if let Some(janusly_sig) = present {
                    if janusly_sig.is_empty() {
                        return false;
                    }
                    let (ts, cands) = parse_header(janusly_sig, "t", "v1");
                    let Ok(seconds) = ts.parse::<i64>() else {
                        return false;
                    };
                    return seconds > 0 && has_sha256_candidate(&cands);
                }
                precheck_sha256_header(headers, "X-Signature-256")
            }
        }
    }

    pub fn routing_event_id(self, headers: &[(String, String)], raw_body: &str) -> String {
        match self {
            Self::GitHub => {
                if raw_body.is_empty() {
                    String::new()
                } else {
                    signed_digest_id(&[raw_body])
                }
            }
            Self::GenericHmac => generic_signed_identity(headers, raw_body).0,
        }
    }

    pub fn verify(
        self,
        headers: &[(String, String)],
        raw_body: &str,
        secret: &str,
        now: DateTime<Utc>,
    ) -> bool {
        match self {
            Self::GitHub => verify_sha256_header(headers, "X-Hub-Signature-256", raw_body, secret),
            Self::GenericHmac => {
                if raw_body.is_empty() || secret.trim().is_empty() {
                    return false;
                }
                let (present, ok) = single_header_val(headers, "X-Janusly-Signature");
                if !ok {
                    return false;
                }
                if let Some(janusly_sig) = present {
                    if janusly_sig.is_empty() {
                        return false;
                    }
                    let (ts_raw, cands) = parse_header(janusly_sig, "t", "v1");
                    let posture = Posture {
                        compose: &|ts, body| format!("{ts}.{body}"),
                        tolerance_seconds: GENERIC_HMAC_REPLAY_WINDOW_SECONDS,
                        timestamp_millis: false,
                        asymmetric_skew_reasons: false,
                    };
                    return verify(&ts_raw, &cands, raw_body, secret, now.timestamp(), &posture)
                        .is_ok();
                }
                verify_sha256_header(headers, "X-Signature-256", raw_body, secret)
            }
        }
    }

    pub fn parse_event(
        self,
        headers: &[(String, String)],
        raw_body: &str,
        now: DateTime<Utc>,
    ) -> Result<NormalizedWebhookEvent, &'static str> {
        match self {
            Self::GitHub => parse_github_event(headers, raw_body, now),
            Self::GenericHmac => parse_generic_hmac_event(headers, raw_body, now),
        }
    }
}

fn github_required_body_key(base_event: &str) -> Option<&'static str> {
    match base_event {
        "ping" => Some("zen"),
        "push" => Some("ref"),
        "pull_request" => Some("pull_request"),
        "pull_request_review" => Some("review"),
        "pull_request_review_comment" => Some("comment"),
        "issues" => Some("issue"),
        "issue_comment" => Some("comment"),
        "release" => Some("release"),
        _ => None,
    }
}

fn read_bounded_str(obj: &Map<String, Value>, key: &str, max_bytes: usize) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .map(|s| truncate_utf8_bytes(s, max_bytes).to_owned())
        .unwrap_or_default()
}

fn parse_github_event(
    headers: &[(String, String)],
    raw_body: &str,
    now: DateTime<Utc>,
) -> Result<NormalizedWebhookEvent, &'static str> {
    let (Some(delivery_id), true) = single_header_val(headers, "X-GitHub-Delivery") else {
        return Err("missing or invalid X-GitHub-Delivery");
    };
    if !is_safe_token(delivery_id, 300) {
        return Err("missing or invalid X-GitHub-Delivery");
    }
    let (Some(raw_event), true) = single_header_val(headers, "X-GitHub-Event") else {
        return Err("missing or invalid X-GitHub-Event");
    };
    let base_event = raw_event.to_ascii_lowercase();
    if !is_safe_token(&base_event, 100) || base_event.contains('.') {
        return Err("missing or invalid X-GitHub-Event");
    }

    let body: Map<String, Value> =
        serde_json::from_str(raw_body).map_err(|_| "body must be a JSON object")?;
    if let Some(req_key) = github_required_body_key(&base_event)
        && body.get(req_key).is_none_or(Value::is_null)
    {
        return Err("body missing required event key");
    }

    let event_id = signed_digest_id(&[raw_body]);
    let mut action = String::new();
    if let Some(raw_action) = body.get("action").and_then(Value::as_str) {
        let trimmed = raw_action.trim().to_ascii_lowercase();
        if is_safe_token(&trimmed, 64) {
            action = trimmed;
        }
    }
    let event_type = if action.is_empty() {
        base_event.clone()
    } else {
        format!("{base_event}.{action}")
    };

    let received_at = format_rfc3339_nano(now);
    let mut payload = Map::new();
    payload.insert("provider".to_owned(), json!("github"));
    payload.insert("eventId".to_owned(), json!(event_id));
    payload.insert("deliveryId".to_owned(), json!(delivery_id));
    payload.insert("event".to_owned(), json!(base_event));
    payload.insert("eventType".to_owned(), json!(event_type));
    payload.insert("occurredAt".to_owned(), json!(received_at));
    payload.insert("receivedAt".to_owned(), json!(received_at));
    if !action.is_empty() {
        payload.insert("action".to_owned(), json!(action));
    }
    if let Some(repo) = body
        .get("repository")
        .and_then(Value::as_object)
        .map(project_github_repo)
        .filter(|m| !m.is_empty())
    {
        payload.insert("repository".to_owned(), Value::Object(repo));
    }
    if let Some(sender) = body
        .get("sender")
        .and_then(Value::as_object)
        .map(project_github_user)
        .filter(|m| !m.is_empty())
    {
        payload.insert("sender".to_owned(), Value::Object(sender));
    }
    if let Some(pr) = body
        .get("pull_request")
        .and_then(Value::as_object)
        .map(|o| project_github_issue_or_pr(o, true))
        .filter(|m| !m.is_empty())
    {
        payload.insert("pullRequest".to_owned(), Value::Object(pr));
    }
    if let Some(issue) = body
        .get("issue")
        .and_then(Value::as_object)
        .map(|o| project_github_issue_or_pr(o, false))
        .filter(|m| !m.is_empty())
    {
        payload.insert("issue".to_owned(), Value::Object(issue));
    }
    if let Some(comment) = body
        .get("comment")
        .and_then(Value::as_object)
        .map(project_github_comment)
        .filter(|m| !m.is_empty())
    {
        payload.insert("comment".to_owned(), Value::Object(comment));
    }
    if let Some(release) = body
        .get("release")
        .and_then(Value::as_object)
        .map(project_github_release)
        .filter(|m| !m.is_empty())
    {
        payload.insert("release".to_owned(), Value::Object(release));
    }
    if base_event == "push" {
        let push = project_github_push(&body);
        if !push.is_empty() {
            payload.insert("push".to_owned(), Value::Object(push));
        }
    }

    Ok(NormalizedWebhookEvent {
        event_id,
        event_type,
        occurred_at: received_at,
        payload,
    })
}

fn project_github_repo(repo: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let v = read_bounded_str(repo, "full_name", 256);
    if !v.is_empty() {
        out.insert("fullName".to_owned(), json!(v));
    }
    let v = read_bounded_str(repo, "name", 128);
    if !v.is_empty() {
        out.insert("name".to_owned(), json!(v));
    }
    if let Some(owner) = repo.get("owner").and_then(Value::as_object) {
        let login = read_bounded_str(owner, "login", 128);
        if !login.is_empty() {
            out.insert("owner".to_owned(), json!(login));
        }
    }
    let v = read_bounded_str(repo, "default_branch", 128);
    if !v.is_empty() {
        out.insert("defaultBranch".to_owned(), json!(v));
    }
    let v = read_bounded_str(repo, "html_url", 512);
    if !v.is_empty() {
        out.insert("htmlUrl".to_owned(), json!(v));
    }
    if let Some(priv_flag) = repo.get("private").and_then(Value::as_bool) {
        out.insert("private".to_owned(), json!(priv_flag));
    }
    out
}

fn project_github_user(user: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let v = read_bounded_str(user, "login", 128);
    if !v.is_empty() {
        out.insert("login".to_owned(), json!(v));
    }
    let v = read_bounded_str(user, "type", 64);
    if !v.is_empty() {
        out.insert("type".to_owned(), json!(v));
    }
    out
}

fn project_github_issue_or_pr(item: &Map<String, Value>, is_pr: bool) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(id) = item.get("id").and_then(Value::as_f64)
        && id > 0.0
    {
        out.insert("id".to_owned(), json!(id as i64));
    }
    if let Some(n) = item.get("number").and_then(Value::as_f64)
        && n > 0.0
    {
        out.insert("number".to_owned(), json!(n as i64));
    }
    let v = read_bounded_str(item, "title", 500);
    if !v.is_empty() {
        out.insert("title".to_owned(), json!(v));
    }
    let v = read_bounded_str(item, "state", 64);
    if !v.is_empty() {
        out.insert("state".to_owned(), json!(v));
    }
    let v = read_bounded_str(item, "html_url", 512);
    if !v.is_empty() {
        out.insert("htmlUrl".to_owned(), json!(v));
    }
    let v = read_bounded_str(item, "body", 2000);
    if !v.is_empty() {
        out.insert("body".to_owned(), json!(v));
    }
    if let Some(u) = item.get("user").and_then(Value::as_object) {
        let login = read_bounded_str(u, "login", 128);
        if !login.is_empty() {
            out.insert("user".to_owned(), json!(login));
        }
    }
    if let Some(raw_labels) = item.get("labels").and_then(Value::as_array) {
        let mut labels = Vec::new();
        for raw in raw_labels {
            if labels.len() >= 20 {
                break;
            }
            if let Some(obj) = raw.as_object() {
                let name = read_bounded_str(obj, "name", 100);
                if !name.is_empty() {
                    labels.push(name);
                }
            }
        }
        if !labels.is_empty() {
            out.insert("labels".to_owned(), json!(labels));
        }
    }
    if is_pr {
        if let Some(draft) = item.get("draft").and_then(Value::as_bool) {
            out.insert("draft".to_owned(), json!(draft));
        }
        if let Some(head) = item.get("head").and_then(Value::as_object) {
            let r = read_bounded_str(head, "ref", 256);
            if !r.is_empty() {
                out.insert("headRef".to_owned(), json!(r));
            }
            let sha = read_bounded_str(head, "sha", 64);
            if !sha.is_empty() {
                out.insert("headSha".to_owned(), json!(sha));
            }
        }
        if let Some(base) = item.get("base").and_then(Value::as_object) {
            let r = read_bounded_str(base, "ref", 256);
            if !r.is_empty() {
                out.insert("baseRef".to_owned(), json!(r));
            }
        }
    }
    out
}

fn project_github_comment(comment: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(id) = comment.get("id").and_then(Value::as_f64)
        && id > 0.0
    {
        out.insert("id".to_owned(), json!(id as i64));
    }
    let v = read_bounded_str(comment, "html_url", 512);
    if !v.is_empty() {
        out.insert("htmlUrl".to_owned(), json!(v));
    }
    let v = read_bounded_str(comment, "body", 2000);
    if !v.is_empty() {
        out.insert("body".to_owned(), json!(v));
    }
    if let Some(u) = comment.get("user").and_then(Value::as_object) {
        let login = read_bounded_str(u, "login", 128);
        if !login.is_empty() {
            out.insert("user".to_owned(), json!(login));
        }
    }
    out
}

fn project_github_release(release: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let v = read_bounded_str(release, "tag_name", 128);
    if !v.is_empty() {
        out.insert("tagName".to_owned(), json!(v));
    }
    let v = read_bounded_str(release, "name", 256);
    if !v.is_empty() {
        out.insert("name".to_owned(), json!(v));
    }
    let v = read_bounded_str(release, "html_url", 512);
    if !v.is_empty() {
        out.insert("htmlUrl".to_owned(), json!(v));
    }
    if let Some(draft) = release.get("draft").and_then(Value::as_bool) {
        out.insert("draft".to_owned(), json!(draft));
    }
    if let Some(pre) = release.get("prerelease").and_then(Value::as_bool) {
        out.insert("prerelease".to_owned(), json!(pre));
    }
    out
}

fn project_github_push(body: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let v = read_bounded_str(body, "ref", 256);
    if !v.is_empty() {
        out.insert("ref".to_owned(), json!(v));
    }
    let v = read_bounded_str(body, "before", 64);
    if !v.is_empty() {
        out.insert("before".to_owned(), json!(v));
    }
    let v = read_bounded_str(body, "after", 64);
    if !v.is_empty() {
        out.insert("after".to_owned(), json!(v));
    }
    let v = read_bounded_str(body, "compare", 512);
    if !v.is_empty() {
        out.insert("compare".to_owned(), json!(v));
    }
    if let Some(commits) = body.get("commits").and_then(Value::as_array) {
        out.insert("commitsCount".to_owned(), json!(commits.len()));
    }
    if let Some(hc) = body.get("head_commit").and_then(Value::as_object) {
        let mut head = Map::new();
        let v = read_bounded_str(hc, "id", 64);
        if !v.is_empty() {
            head.insert("id".to_owned(), json!(v));
        }
        let v = read_bounded_str(hc, "message", 500);
        if !v.is_empty() {
            head.insert("message".to_owned(), json!(v));
        }
        let v = read_bounded_str(hc, "url", 512);
        if !v.is_empty() {
            head.insert("url".to_owned(), json!(v));
        }
        if let Some(author) = hc.get("author").and_then(Value::as_object) {
            let username = read_bounded_str(author, "username", 128);
            if !username.is_empty() {
                head.insert("author".to_owned(), json!(username));
            } else {
                let name = read_bounded_str(author, "name", 128);
                if !name.is_empty() {
                    head.insert("author".to_owned(), json!(name));
                }
            }
        }
        if !head.is_empty() {
            out.insert("headCommit".to_owned(), Value::Object(head));
        }
    }
    out
}

fn generic_signed_identity(headers: &[(String, String)], raw_body: &str) -> (String, String) {
    if raw_body.is_empty() {
        return (String::new(), String::new());
    }
    let mut event_type = "webhook".to_owned();
    let mut body_id = String::new();
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw_body) {
        if let Some(t) = obj.get("type").and_then(Value::as_str) {
            let candidate = t.trim();
            if is_safe_token(candidate, 120) {
                event_type = candidate.to_owned();
            }
        }
        if let Some(id_val) = obj.get("id") {
            let text = match id_val {
                Value::String(s) => Some(s.trim().to_owned()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            if let Some(t) = text
                && is_safe_token(&t, 300)
            {
                body_id = t;
            }
        }
    }
    if !body_id.is_empty() {
        return (format!("id:{body_id}"), event_type);
    }
    let timestamp = match single_header_val(headers, "X-Janusly-Signature") {
        (Some(sig), true) => parse_header(sig, "t", "v1").0,
        _ => String::new(),
    };
    (signed_digest_id(&[&timestamp, raw_body]), event_type)
}

fn sanitize_generic_object(obj: &Map<String, Value>, depth: usize) -> Map<String, Value> {
    if depth >= GENERIC_MAX_DEPTH {
        return Map::new();
    }
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    keys.truncate(GENERIC_MAX_KEYS_PER_OBJECT);
    let mut out = Map::with_capacity(keys.len());
    for k in keys {
        let key = truncate_utf8_bytes(k, 128).to_owned();
        out.insert(key, sanitize_generic_value(&obj[k], depth + 1));
    }
    out
}

fn sanitize_generic_value(v: &Value, depth: usize) -> Value {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => v.clone(),
        Value::String(s) => {
            Value::String(truncate_utf8_bytes(s, GENERIC_MAX_STRING_BYTES).to_owned())
        }
        Value::Object(map) => {
            if depth >= GENERIC_MAX_DEPTH {
                Value::Null
            } else {
                Value::Object(sanitize_generic_object(map, depth))
            }
        }
        Value::Array(items) => {
            if depth >= GENERIC_MAX_DEPTH {
                return Value::Array(Vec::new());
            }
            Value::Array(
                items
                    .iter()
                    .take(GENERIC_MAX_ITEMS_PER_ARRAY)
                    .map(|item| sanitize_generic_value(item, depth + 1))
                    .collect(),
            )
        }
    }
}

fn parse_generic_hmac_event(
    headers: &[(String, String)],
    raw_body: &str,
    now: DateTime<Utc>,
) -> Result<NormalizedWebhookEvent, &'static str> {
    let (event_id, event_type) = generic_signed_identity(headers, raw_body);
    if event_id.is_empty() {
        return Err("missing event id");
    }
    let decoded: Map<String, Value> =
        serde_json::from_str(raw_body).map_err(|_| "body must be a JSON object")?;
    let bounded = sanitize_generic_object(&decoded, 0);
    let encoded = serde_json::to_vec(&bounded).map_err(|_| "encode error")?;
    if encoded.len() > GENERIC_MAX_PAYLOAD_JSON_BYTES {
        return Err("projected payload exceeds size limit");
    }
    let received_at = format_rfc3339_nano(now);
    let mut payload = Map::new();
    payload.insert("provider".to_owned(), json!("generic_hmac"));
    payload.insert("eventId".to_owned(), json!(event_id));
    payload.insert("eventType".to_owned(), json!(event_type));
    payload.insert("occurredAt".to_owned(), json!(received_at));
    payload.insert("receivedAt".to_owned(), json!(received_at));
    payload.insert("data".to_owned(), Value::Object(bounded));
    Ok(NormalizedWebhookEvent {
        event_id,
        event_type,
        occurred_at: received_at,
        payload,
    })
}

/* --------------------- PagerDuty V3 Webhook ------------------------------- */

#[derive(Debug, Clone)]
pub struct PagerDutyWebhookEvent {
    pub event_id: String,
    pub event_type: String,
    pub incident_id: String,
    pub incident_title: Option<String>,
    pub service_id: Option<String>,
    pub urgency: Option<String>,
    pub occurred_at: String,
}

pub fn precheck_pagerduty_signature(headers: &[(String, String)]) -> bool {
    let (Some(sig_header), true) = single_header_val(headers, "X-PagerDuty-Signature") else {
        return false;
    };
    let (_, cands) = parse_header(sig_header, "", "v1");
    has_sha256_candidate(&cands)
}

pub fn verify_pagerduty_signature(raw_body: &str, sig_header: &str, secret: &str) -> bool {
    if raw_body.is_empty() || sig_header.is_empty() {
        return false;
    }
    let (_, cands) = parse_header(sig_header, "", "v1");
    let posture = Posture {
        compose: &|_, body| body.to_owned(),
        tolerance_seconds: 0,
        timestamp_millis: false,
        asymmetric_skew_reasons: false,
    };
    verify("", &cands, raw_body, secret, 0, &posture).is_ok()
}

pub fn parse_pagerduty_routing_event_id(raw_body: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(raw_body) else {
        return String::new();
    };
    val.get("event")
        .and_then(|e| e.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 300)
        .unwrap_or("")
        .to_owned()
}

pub fn pagerduty_trigger_event_id(
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    provider_event_id: &str,
) -> String {
    let joined = [org_id, workflow_id, node_id, provider_event_id].join("\x00");
    format!(
        "pagerduty_{}",
        hex::encode(Sha256::digest(joined.as_bytes()))
    )
}

pub fn parse_pagerduty_webhook_body(raw_body: &str) -> Option<PagerDutyWebhookEvent> {
    let root = serde_json::from_str::<Value>(raw_body).ok()?;
    let event = root.get("event")?.as_object()?;
    let event_id = event.get("id")?.as_str()?;
    let event_type = event.get("event_type")?.as_str()?;
    let occurred_raw = event.get("occurred_at")?.as_str()?;
    let data = event.get("data")?.as_object()?;
    if event_id.is_empty()
        || event_id.len() > 300
        || event_type.is_empty()
        || event_type.len() > 120
    {
        return None;
    }
    let incident = if data.get("type").and_then(Value::as_str) == Some("incident") {
        Some(data)
    } else {
        data.get("incident").and_then(Value::as_object)
    };

    let read_str = |rec: Option<&Map<String, Value>>, key: &str, max: usize, trunc: bool| {
        let s = rec?.get(key)?.as_str()?;
        if s.is_empty() {
            return None;
        }
        if s.len() > max {
            if !trunc {
                return None;
            }
            return Some(truncate_utf8_bytes(s, max).to_owned());
        }
        Some(s.to_owned())
    };

    let incident_id =
        read_str(incident, "id", 300, false).or_else(|| read_str(Some(data), "id", 300, false))?;
    let service_id = incident
        .and_then(|inc| inc.get("service").and_then(Value::as_object))
        .and_then(|svc| read_str(Some(svc), "id", 300, false))
        .or_else(|| {
            data.get("service")
                .and_then(Value::as_object)
                .and_then(|svc| read_str(Some(svc), "id", 300, false))
        });
    let incident_title = read_str(incident, "title", 2000, true)
        .or_else(|| read_str(Some(data), "title", 2000, true));
    let urgency = read_str(incident, "urgency", 100, false)
        .or_else(|| read_str(Some(data), "urgency", 100, false));
    let parsed_ts = DateTime::parse_from_rfc3339(occurred_raw)
        .ok()?
        .with_timezone(&Utc);
    Some(PagerDutyWebhookEvent {
        event_id: event_id.to_owned(),
        event_type: event_type.to_owned(),
        incident_id,
        incident_title,
        service_id,
        urgency,
        occurred_at: format_rfc3339_nano(parsed_ts),
    })
}

/* --------------------- Slack Interactions Callback ------------------------ */

pub fn slack_required_permission(action_id: &str) -> &'static str {
    match action_id {
        SLACK_ACTION_RECOVERY_ACKNOWLEDGE
        | SLACK_ACTION_RECOVERY_ASSIGN_TO_ME
        | SLACK_ACTION_RECOVERY_OPEN => "recovery.write",
        SLACK_ACTION_TOOL_APPROVAL_APPROVE
        | SLACK_ACTION_TOOL_APPROVAL_DENY
        | SLACK_ACTION_NODE_APPROVAL_APPROVE => "runs.start",
        SLACK_ACTION_NODE_APPROVAL_REJECT => "runs.cancel",
        SLACK_ACTION_AGENT_GATE_APPROVE | SLACK_ACTION_AGENT_GATE_DENY => "agents.write",
        SLACK_ACTION_PUBLISH_APPROVE | SLACK_ACTION_PUBLISH_REJECT => "workflows.write",
        _ => "",
    }
}

pub fn is_slack_recovery_action(action_id: &str) -> bool {
    matches!(
        action_id,
        SLACK_ACTION_RECOVERY_ACKNOWLEDGE
            | SLACK_ACTION_RECOVERY_ASSIGN_TO_ME
            | SLACK_ACTION_RECOVERY_OPEN
    )
}

pub fn verify_slack_signature(
    timestamp_header: &str,
    signature_header: &str,
    raw_body: &str,
    secret: &str,
    now_unix: i64,
) -> Result<i64, &'static str> {
    if secret.is_empty() {
        return Err("missing_secret");
    }
    if !SLACK_TS_PATTERN.is_match(timestamp_header) {
        return Err("malformed_timestamp");
    }
    if !SLACK_SIG_PATTERN.is_match(signature_header) {
        return Err("malformed_signature");
    }
    let hex_part = signature_header
        .strip_prefix("v0=")
        .ok_or("malformed_signature")?
        .to_owned();
    let posture = Posture {
        compose: &|t, body| format!("v0:{t}:{body}"),
        tolerance_seconds: SLACK_SIGNATURE_MAX_AGE_SECONDS,
        timestamp_millis: false,
        asymmetric_skew_reasons: false,
    };
    verify(
        timestamp_header,
        &[hex_part],
        raw_body,
        secret,
        now_unix,
        &posture,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackInteraction {
    pub team_id: String,
    pub slack_user_id: String,
    pub action_id: String,
    pub value: String,
}

pub fn parse_slack_interaction_payload(raw_body: &str) -> Option<SlackInteraction> {
    let mut payloads: Vec<String> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(raw_body.as_bytes()) {
        if k == "payload" {
            payloads.push(v.into_owned());
        }
    }
    if payloads.len() != 1 {
        return None;
    }
    let root: Value = serde_json::from_str(&payloads[0]).ok()?;
    if root.get("type").and_then(Value::as_str) != Some("block_actions") {
        return None;
    }
    let team_id = root
        .get("team")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let slack_user_id = root
        .get("user")
        .and_then(|u| u.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let actions = root.get("actions").and_then(Value::as_array)?;
    if actions.len() != 1 {
        return None;
    }
    let action_id = actions[0].get("action_id").and_then(Value::as_str)?;
    let value = actions[0].get("value").and_then(Value::as_str)?;
    if value.is_empty() || value.len() > 256 || slack_required_permission(action_id).is_empty() {
        return None;
    }
    Some(SlackInteraction {
        team_id: team_id.to_owned(),
        slack_user_id: slack_user_id.to_owned(),
        action_id: action_id.to_owned(),
        value: value.to_owned(),
    })
}

pub fn slack_receipt_id(connection_id: &str, timestamp: i64, raw_body: &str) -> String {
    let raw = serde_json::to_vec(&json!([connection_id, timestamp, raw_body])).unwrap_or_default();
    hex::encode(Sha256::digest(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, Mac};
    type HmacSha256 = Hmac<Sha256>;

    fn sign_hex(secret: &str, payload: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(payload.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn dedupe_key_evaluates_paths_and_templates() {
        let payload = json!({
            "payload": { "invoiceId": "inv_42", "attempt": 2 }
        })
        .as_object()
        .unwrap()
        .clone();
        assert_eq!(
            evaluate_trigger_dedupe_key("payload.invoiceId", &payload, 512).as_deref(),
            Some("inv_42")
        );
        assert_eq!(
            evaluate_trigger_dedupe_key(
                "inv:{{event.payload.invoiceId}}:{{trigger.payload.attempt}}",
                &payload,
                512
            )
            .as_deref(),
            Some("inv:inv_42:2")
        );
        assert_eq!(
            evaluate_trigger_dedupe_key("payload.missing", &payload, 512),
            None
        );
    }

    #[test]
    fn github_and_generic_hmac_verify_and_parse() {
        let secret = "whsec_gh_test";
        let body = r#"{"action":"opened","pull_request":{"id":9,"number":12,"title":"Fix"},"repository":{"full_name":"acme/app"}}"#;
        let sig = format!("sha256={}", sign_hex(secret, body));
        let headers = vec![
            ("X-Hub-Signature-256".to_owned(), sig),
            ("X-GitHub-Delivery".to_owned(), "deliv-1".to_owned()),
            ("X-GitHub-Event".to_owned(), "pull_request".to_owned()),
        ];
        let gh = WebhookProviderKind::GitHub;
        assert!(gh.precheck(&headers));
        assert!(gh.verify(&headers, body, secret, Utc::now()));
        let ev = gh.parse_event(&headers, body, Utc::now()).expect("parsed");
        assert_eq!(ev.event_type, "pull_request.opened");
        assert!(event_matches_allowed(
            &ev.event_type,
            &["pull_request".to_owned()]
        ));

        let g_body = r#"{"id":"evt_7","type":"invoice.paid","amount":100}"#;
        let now = Utc::now();
        let ts = now.timestamp().to_string();
        let g_sig = format!("t={ts},v1={}", sign_hex(secret, &format!("{ts}.{g_body}")));
        let g_headers = vec![("X-Janusly-Signature".to_owned(), g_sig)];
        let ghmac = WebhookProviderKind::GenericHmac;
        assert!(ghmac.precheck(&g_headers));
        assert!(ghmac.verify(&g_headers, g_body, secret, now));
        let gev = ghmac.parse_event(&g_headers, g_body, now).expect("parsed");
        assert_eq!(gev.event_id, "id:evt_7");
        assert_eq!(gev.event_type, "invoice.paid");
    }

    #[test]
    fn pagerduty_and_slack_signature_and_parse() {
        let pd_secret = "pd_secret_123";
        let pd_body = r#"{"event":{"id":"ev1","event_type":"incident.triggered","occurred_at":"2026-01-01T00:00:00Z","data":{"type":"incident","id":"P123","title":"DB down","urgency":"high","service":{"id":"S1"}}}}"#;
        let pd_sig = format!("v1={}", sign_hex(pd_secret, pd_body));
        let pd_headers = vec![("X-PagerDuty-Signature".to_owned(), pd_sig.clone())];
        assert!(precheck_pagerduty_signature(&pd_headers));
        assert!(verify_pagerduty_signature(pd_body, &pd_sig, pd_secret));
        let pd_ev = parse_pagerduty_webhook_body(pd_body).expect("parsed");
        assert_eq!(pd_ev.incident_id, "P123");
        assert_eq!(pd_ev.service_id.as_deref(), Some("S1"));

        let slack_secret = "slack_secret_456";
        let now = 1_700_000_000_i64;
        let ts = now.to_string();
        let payload_json = r#"{"type":"block_actions","team":{"id":"T1"},"user":{"id":"U1"},"actions":[{"action_id":"janusly_recovery_acknowledge","value":"item-1"}]}"#;
        let form = format!(
            "payload={}",
            url::form_urlencoded::byte_serialize(payload_json.as_bytes()).collect::<String>()
        );
        let s_sig = format!("v0={}", sign_hex(slack_secret, &format!("v0:{ts}:{form}")));
        assert_eq!(
            verify_slack_signature(&ts, &s_sig, &form, slack_secret, now),
            Ok(now)
        );
        let parsed = parse_slack_interaction_payload(&form).expect("parsed");
        assert_eq!(parsed.team_id, "T1");
        assert_eq!(parsed.action_id, SLACK_ACTION_RECOVERY_ACKNOWLEDGE);
    }
}
