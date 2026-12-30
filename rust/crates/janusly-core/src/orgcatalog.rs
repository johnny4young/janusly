use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::orgconfig::scrub_secret_shapes;

pub const MAX_SYNC_ENTRIES: usize = 500;
pub const MAX_LINKS_PER_ENTRY: usize = 50;
pub const MAX_PATH_SEGMENTS: usize = 3;
pub const MAX_LOOKUP_HOPS: usize = MAX_PATH_SEGMENTS - 1;
pub const MAX_ATTRIBUTES_BYTES: usize = 16 << 10;
pub const MAX_ATTRIBUTES_DEPTH: usize = 8;
pub const MAX_COALESCE_KEYS: usize = 10;
pub const DEFAULT_LIST_LIMIT: i32 = 100;
pub const MAX_LIST_LIMIT: i32 = 500;
pub const MAX_REPORTED_OWNERS: usize = 10;
pub const MAX_CATALOG_PATH_BYTES: usize = 256;
pub const MAX_CATALOG_KEY_RUNES: usize = 128;

pub const REDACTED_PLACEHOLDER: &str = "[redacted]";

const CATALOG_SENSITIVE_KEY_PARTS: &[&str] = &[
    "secret",
    "password",
    "passwd",
    "token",
    "apikey",
    "privatekey",
    "accesskey",
    "routingkey",
    "integrationkey",
    "signingkey",
    "webhook",
    "connectionstring",
    "credential",
];

static CATALOG_SLUG_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").unwrap());

static CATALOG_SEGMENT_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$").unwrap());

static SENSITIVE_KEY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?i:secret|password|token)(?:$|[_-].*|[A-Z].*)$|^(?i)(api[_-]?key|authorization|cookie|x-api-key|client[_-]?secret|private[_-]?key|(api|access|refresh|id)[_-]?token|x-auth-token|set-cookie|proxy-authorization|credentials|passwd|api[_-]?secret)$",
    )
    .unwrap()
});

static SECRET_VALUE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[a-z][a-z0-9+.-]*://[^/\s@]*:[^/\s@]+@|hooks\.slack\.com/services/|discord(?:app)?\.com/api/webhooks/",
    )
    .unwrap()
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    InvalidInput(String),
    HopLimitExceeded(String),
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(msg) | Self::HopLimitExceeded(msg) => f.write_str(msg),
        }
    }
}

pub fn has_control_chars(s: &str) -> bool {
    s.chars()
        .any(|r| r.is_control() || matches!(r, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
}

pub fn is_prototype_key(key: &str) -> bool {
    matches!(key, "__proto__" | "constructor" | "prototype")
}

pub fn is_sensitive_key(key: &str) -> bool {
    SENSITIVE_KEY_PATTERN.is_match(key)
}

pub fn is_sensitive_attribute_key(key: &str) -> bool {
    if is_sensitive_key(key) {
        return true;
    }
    let normalized: String = key
        .chars()
        .filter(|&c| !matches!(c, '_' | '-' | '.' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    if CATALOG_SENSITIVE_KEY_PARTS
        .iter()
        .any(|part| normalized.contains(part))
    {
        return true;
    }
    normalized.ends_with("dsn")
}

pub fn validate_slug(slug: &str) -> Result<(), CatalogError> {
    validate_named_slug("slug", slug)
}

pub fn validate_relation(relation: &str) -> Result<(), CatalogError> {
    validate_named_slug("relation", relation)
}

fn validate_named_slug(label: &str, slug: &str) -> Result<(), CatalogError> {
    if !CATALOG_SLUG_PATTERN.is_match(slug) {
        return Err(CatalogError::InvalidInput(format!(
            "invalid catalog input: {label} must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"
        )));
    }
    Ok(())
}

pub fn validate_external_key(key: &str) -> Result<(), CatalogError> {
    if key.is_empty() || key.trim() != key {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: externalKey must be non-empty without leading or trailing whitespace".to_owned(),
        ));
    }
    if key.chars().count() > MAX_CATALOG_KEY_RUNES {
        return Err(CatalogError::InvalidInput(format!(
            "invalid catalog input: externalKey must be at most {MAX_CATALOG_KEY_RUNES} characters"
        )));
    }
    if has_control_chars(key) {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: externalKey must not contain control characters".to_owned(),
        ));
    }
    Ok(())
}

pub fn validate_type_name(name: &str) -> Result<String, CatalogError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 120 {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: name must be 1 to 120 characters".to_owned(),
        ));
    }
    if has_control_chars(trimmed) {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: name must not contain control characters".to_owned(),
        ));
    }
    Ok(scrub_secret_shapes(trimmed))
}

pub fn validate_entry_name(name: &str) -> Result<String, CatalogError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 200 {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: entry name must be 1 to 200 characters".to_owned(),
        ));
    }
    if has_control_chars(trimmed) {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: entry name must not contain control characters".to_owned(),
        ));
    }
    Ok(scrub_secret_shapes(trimmed))
}

pub fn validate_description(description: &str) -> Result<String, CatalogError> {
    let trimmed = description.trim();
    if trimmed.chars().count() > 500 {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: description must be at most 500 characters".to_owned(),
        ));
    }
    Ok(scrub_secret_shapes(trimmed))
}

pub fn validate_source(source: &str) -> Result<String, CatalogError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Ok("api".to_owned());
    }
    if trimmed.chars().count() > 64 || has_control_chars(trimmed) {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: source must be 1 to 64 printable characters".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_lookup_path(path: &str) -> Result<Vec<String>, CatalogError> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    if path.len() > MAX_CATALOG_PATH_BYTES {
        return Err(CatalogError::InvalidInput(format!(
            "invalid catalog input: lookup path exceeds {MAX_CATALOG_PATH_BYTES} bytes"
        )));
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.len() > MAX_PATH_SEGMENTS {
        return Err(CatalogError::HopLimitExceeded(format!(
            "catalog lookup exceeds maximum 2 relation hops: path has {} segments (max {} relation hops plus 1 attribute)",
            segments.len(),
            MAX_PATH_SEGMENTS - 1
        )));
    }
    for segment in &segments {
        if !CATALOG_SEGMENT_PATTERN.is_match(segment) || is_prototype_key(segment) {
            return Err(CatalogError::InvalidInput(format!(
                "invalid catalog input: invalid path segment {segment:?}"
            )));
        }
    }
    Ok(segments.into_iter().map(str::to_owned).collect())
}

pub fn sanitize_attributes(
    attrs: Option<&Map<String, Value>>,
) -> Result<(Map<String, Value>, usize), CatalogError> {
    let Some(attrs) = attrs else {
        return Ok((Map::new(), 0));
    };
    let mut redacted = 0usize;
    let clean = sanitize_object(attrs, 1, &mut redacted, true)?;
    let raw = serde_json::to_vec(&Value::Object(clean.clone())).map_err(|_| {
        CatalogError::InvalidInput(
            "invalid catalog input: attributes must be valid JSON".to_owned(),
        )
    })?;
    let growth = fixed_point_growth_map(&clean);
    if raw.len().saturating_add(growth) > MAX_ATTRIBUTES_BYTES {
        return Err(CatalogError::InvalidInput(format!(
            "invalid catalog input: attributes exceed {MAX_ATTRIBUTES_BYTES} bytes"
        )));
    }
    Ok((clean, redacted))
}

pub fn decode_sanitized_attributes(raw: &Value) -> Map<String, Value> {
    let Some(obj) = raw.as_object() else {
        return Map::new();
    };
    let mut redacted = 0usize;
    sanitize_object(obj, 1, &mut redacted, false).unwrap_or_default()
}

fn sanitize_object(
    input: &Map<String, Value>,
    depth: usize,
    redacted: &mut usize,
    validate_numbers: bool,
) -> Result<Map<String, Value>, CatalogError> {
    if depth > MAX_ATTRIBUTES_DEPTH {
        return Err(CatalogError::InvalidInput(format!(
            "invalid catalog input: attributes exceed maximum nesting depth {MAX_ATTRIBUTES_DEPTH}"
        )));
    }
    let mut out = Map::with_capacity(input.len());
    for (key, val) in input {
        if is_prototype_key(key) || has_control_chars(key) {
            return Err(CatalogError::InvalidInput(format!(
                "invalid catalog input: invalid attribute key {key:?}"
            )));
        }
        if is_sensitive_attribute_key(key) {
            out.insert(key.clone(), Value::String(REDACTED_PLACEHOLDER.to_owned()));
            *redacted += 1;
            continue;
        }
        let clean_val = sanitize_value(val, depth + 1, redacted, validate_numbers)?;
        out.insert(key.clone(), clean_val);
    }
    Ok(out)
}

fn sanitize_value(
    val: &Value,
    depth: usize,
    redacted: &mut usize,
    validate_numbers: bool,
) -> Result<Value, CatalogError> {
    if depth > MAX_ATTRIBUTES_DEPTH {
        return Err(CatalogError::InvalidInput(format!(
            "invalid catalog input: attributes exceed maximum nesting depth {MAX_ATTRIBUTES_DEPTH}"
        )));
    }
    match val {
        Value::String(s) => {
            if SECRET_VALUE_PATTERN.is_match(s) {
                *redacted += 1;
                return Ok(Value::String(REDACTED_PLACEHOLDER.to_owned()));
            }
            let scrubbed = scrub_secret_shapes(s);
            if scrubbed != *s {
                *redacted += 1;
            }
            Ok(Value::String(scrubbed))
        }
        Value::Number(n) => {
            if validate_numbers {
                validate_json_number(&n.to_string())?;
            }
            Ok(Value::Number(n.clone()))
        }
        Value::Object(obj) => Ok(Value::Object(sanitize_object(
            obj,
            depth,
            redacted,
            validate_numbers,
        )?)),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(sanitize_value(item, depth + 1, redacted, validate_numbers)?);
            }
            Ok(Value::Array(out))
        }
        Value::Bool(b) => Ok(Value::Bool(*b)),
        Value::Null => Ok(Value::Null),
    }
}

fn validate_json_number(s: &str) -> Result<(), CatalogError> {
    let f: f64 = s.parse().map_err(|_| {
        CatalogError::InvalidInput(
            "invalid catalog input: numeric attribute out of range".to_owned(),
        )
    })?;
    if !f.is_finite() {
        return Err(CatalogError::InvalidInput(
            "invalid catalog input: numeric attribute out of range".to_owned(),
        ));
    }
    if let Some(idx) = s.find(['e', 'E']) {
        let exp: i32 = s[idx + 1..].parse().map_err(|_| {
            CatalogError::InvalidInput(
                "invalid catalog input: numeric attribute exponent out of range".to_owned(),
            )
        })?;
        if !(-324..=308).contains(&exp) {
            return Err(CatalogError::InvalidInput(
                "invalid catalog input: numeric attribute exponent out of range".to_owned(),
            ));
        }
    }
    Ok(())
}

fn fixed_point_growth_map(map: &Map<String, Value>) -> usize {
    map.values().map(fixed_point_growth_val).sum()
}

fn fixed_point_growth_val(val: &Value) -> usize {
    match val {
        Value::Number(n) => {
            let s = n.to_string();
            fixed_point_len(&s).saturating_sub(s.len())
        }
        Value::Object(map) => fixed_point_growth_map(map),
        Value::Array(items) => items.iter().map(fixed_point_growth_val).sum(),
        _ => 0,
    }
}

fn fixed_point_len(s: &str) -> usize {
    let Some(idx) = s.find(['e', 'E']) else {
        return s.len();
    };
    let Ok(exp) = s[idx + 1..].parse::<isize>() else {
        return s.len();
    };
    let mut mantissa = &s[..idx];
    let mut sign = 0usize;
    if let Some(rest) = mantissa.strip_prefix('-') {
        mantissa = rest;
        sign = 1;
    }
    let (int_part, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let int_digits = (int_part.len() as isize + exp).max(1) as usize;
    let mut n = sign + int_digits;
    let scale = frac.len() as isize - exp;
    if scale > 0 {
        n += 1 + scale as usize;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn slug_key_and_path_validation_matches_contract() {
        assert!(validate_slug("services").is_ok());
        assert!(validate_slug("on_call-2").is_ok());
        assert!(validate_slug("BadSlug").is_err());
        assert!(validate_slug("-bad").is_err());

        assert!(validate_external_key("payments-api").is_ok());
        assert!(validate_external_key(" leading").is_err());
        assert!(validate_external_key("bad\u{200b}key").is_err());

        assert_eq!(validate_lookup_path("").unwrap(), Vec::<String>::new());
        assert_eq!(
            validate_lookup_path("owner.escalation.slackChannel").unwrap(),
            vec!["owner", "escalation", "slackChannel"]
        );
        assert!(matches!(
            validate_lookup_path("a.b.c.d"),
            Err(CatalogError::HopLimitExceeded(_))
        ));
        assert!(validate_lookup_path("a.__proto__").is_err());
    }

    #[test]
    fn sanitize_attributes_redacts_sensitive_keys_and_values() {
        let fake_tok = format!("ghp_{}", "a".repeat(24));
        let fake_dsn = format!("{}://{}:{}@db.internal/app", "postgres", "u", "p");
        let fake_hook = format!("https://{}/{}/T0/B0/XYZ", "hooks.slack.com", "services");
        let input = json!({
            "team": "payments",
            "replicas": 42,
            "routing_key": "pd-route-1",
            "dbDsn": fake_dsn,
            "slackWebhook": fake_hook,
            "note": format!("leak {fake_tok} here"),
            "tokens": 42
        });
        assert!(!is_sensitive_key("tokens"));
        assert!(is_sensitive_attribute_key("tokens"));
        let (clean, redacted) = sanitize_attributes(input.as_object()).unwrap();
        assert_eq!(clean["team"], "payments");
        assert_eq!(clean["replicas"], 42);
        assert_eq!(clean["tokens"], REDACTED_PLACEHOLDER);
        assert_eq!(clean["routing_key"], REDACTED_PLACEHOLDER);
        assert_eq!(clean["dbDsn"], REDACTED_PLACEHOLDER);
        assert_eq!(clean["slackWebhook"], REDACTED_PLACEHOLDER);
        assert_eq!(clean["note"], "leak [redacted] here");
        assert_eq!(redacted, 5);
    }

    #[test]
    fn sanitize_attributes_rejects_prototype_keys_and_excess_depth() {
        let proto = json!({ "__proto__": { "admin": true } });
        assert!(sanitize_attributes(proto.as_object()).is_err());

        let mut deep = json!({ "leaf": 1 });
        for _ in 0..10 {
            deep = json!({ "nested": deep });
        }
        assert!(sanitize_attributes(deep.as_object()).is_err());
    }
}
