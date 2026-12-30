use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use chrono_tz::Tz;
use psl::Psl;
use regex::Regex;
use serde_json::{Map, Value};
use url::Url;

use crate::grammar::{
    validate_catalog_key, validate_catalog_path, validate_catalog_slug, whole_template_reference,
};
use crate::tools::{ToolField, builtin_catalog_entries};

/* --------------------- HTTP Contract Validation --------------------------- */

pub const HTTP_DEFAULT_TIMEOUT_MS: i64 = 30_000;
pub const HTTP_MAX_TIMEOUT_MS: i64 = 600_000;
pub const HTTP_DEFAULT_MAX_RESPONSE_BYTES: i64 = 1_000_000;
pub const HTTP_MAX_RESPONSE_BYTES: i64 = 64 * 1_048_576;
pub const HTTP_DEFAULT_MAX_REDIRECTS: i64 = 5;
pub const HTTP_MAX_REDIRECTS: i64 = 20;
pub const HTTP_MIN_STREAM_PREVIEW: i64 = 1_024;
pub const HTTP_MAX_STREAM_PREVIEW: i64 = 1_048_576;
pub const HTTP_MAX_URL_BYTES: usize = 4_096;
pub const HTTP_MAX_HEADER_COUNT: usize = 64;
pub const HTTP_MAX_HEADER_NAME_BYTES: usize = 128;
pub const HTTP_MAX_CREDENTIAL_NAME_BYTES: usize = 200;
pub const HTTP_MAX_HEADER_VALUE_BYTES: usize = 8 << 10;
pub const HTTP_MAX_HEADER_BYTES: usize = 32 << 10;
pub const HTTP_MAX_REQUEST_BODY_BYTES: usize = 2 << 20;

static METHOD_TOKEN_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$").expect("valid method regex"));
static HOST_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(\*\.)?[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$",
    )
    .expect("valid host regex")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpConfigErrorKind {
    MissingUrl,
    InvalidConfig,
}

#[derive(Debug, Clone)]
pub struct HttpConfigError {
    pub kind: HttpConfigErrorKind,
    pub message: String,
}

fn http_invalid(msg: impl Into<String>) -> HttpConfigError {
    HttpConfigError {
        kind: HttpConfigErrorKind::InvalidConfig,
        message: msg.into(),
    }
}

fn is_forbidden_request_header(lower: &str) -> bool {
    matches!(
        lower,
        "connection"
            | "content-length"
            | "host"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn is_forbidden_webhook_header(lower: &str) -> bool {
    matches!(
        lower,
        "authorization"
            | "connection"
            | "content-length"
            | "content-type"
            | "host"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn valid_http_header_name(name: &str) -> bool {
    !name.is_empty() && METHOD_TOKEN_PATTERN.is_match(name)
}

fn valid_http_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b) || b >= 0x80)
}

fn registrable_wildcard_suffix(suffix: &str) -> bool {
    if !suffix.contains('.') {
        return false;
    }
    if suffix
        .rsplit('.')
        .next()
        .is_some_and(|last| last.parse::<u32>().is_ok())
    {
        return false;
    }
    let Some(ps) = psl::List.suffix(suffix.as_bytes()) else {
        return false;
    };
    ps.as_bytes() != suffix.as_bytes()
}

pub fn bounded_whole_number(value: &Value, minimum: i64, maximum: i64) -> Option<i64> {
    let n = value.as_f64()?;
    if !n.is_finite() || n.trunc() != n || n < (minimum as f64) || n > (maximum as f64) {
        return None;
    }
    Some(n as i64)
}

pub fn is_valid_json_number(value: &Value) -> bool {
    value.as_f64().is_some_and(f64::is_finite)
}

fn parse_absolute_http_url(url_text: &str) -> bool {
    if url_text.contains('#') {
        return false;
    }
    let Ok(parsed) = Url::parse(url_text) else {
        return false;
    };
    (parsed.scheme() == "http" || parsed.scheme() == "https")
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.fragment().is_none()
}

fn validate_http_headers(
    headers: &Map<String, Value>,
) -> Result<HashMap<String, String>, HttpConfigError> {
    if headers.len() > HTTP_MAX_HEADER_COUNT {
        return Err(http_invalid(format!(
            "http.headers supports at most {HTTP_MAX_HEADER_COUNT} entries"
        )));
    }
    let mut resolved = HashMap::with_capacity(headers.len());
    let mut seen = HashSet::with_capacity(headers.len());
    let mut total = 0usize;
    for (name, raw_val) in headers {
        let Some(value) = raw_val.as_str() else {
            return Err(http_invalid(format!(
                "http.headers[{name:?}] must be a string"
            )));
        };
        let lower = name.to_ascii_lowercase();
        total += name.len() + value.len();
        if name.is_empty()
            || name.len() > HTTP_MAX_HEADER_NAME_BYTES
            || value.len() > HTTP_MAX_HEADER_VALUE_BYTES
            || !valid_http_header_name(name)
            || !valid_http_header_value(value)
        {
            return Err(http_invalid(
                "http.headers must use valid bounded HTTP names and values",
            ));
        }
        if is_forbidden_request_header(&lower) {
            return Err(http_invalid(format!(
                "http.headers[{name:?}] is controlled by the transport"
            )));
        }
        if !seen.insert(lower) {
            return Err(http_invalid(
                "http.headers must be unique case-insensitively",
            ));
        }
        resolved.insert(name.clone(), value.to_owned());
    }
    if total > HTTP_MAX_HEADER_BYTES {
        return Err(http_invalid(format!(
            "http.headers exceeds {HTTP_MAX_HEADER_BYTES} bytes"
        )));
    }
    Ok(resolved)
}

fn validate_http_auth_config(
    raw: &Value,
    headers: &HashMap<String, String>,
) -> Result<(), HttpConfigError> {
    let Some(obj) = raw.as_object() else {
        return Err(http_invalid("http.auth must be an object"));
    };
    let auth_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    if auth_type != "bearer" && auth_type != "api_key_header" {
        return Err(http_invalid(
            "http.auth.type must be bearer or api_key_header",
        ));
    }
    let Some(cred_raw) = obj.get("credential").and_then(Value::as_str) else {
        return Err(http_invalid("http.auth.credential must be a string"));
    };
    let cred = cred_raw.trim();
    if cred.is_empty()
        || cred != cred_raw
        || cred.len() > HTTP_MAX_CREDENTIAL_NAME_BYTES
        || cred.contains(['\r', '\n'])
        || cred.contains("{{")
    {
        return Err(http_invalid(
            "http.auth.credential must be a fixed, trimmed, non-empty credential name",
        ));
    }

    let header_name = if auth_type == "api_key_header" {
        let Some(raw_h) = obj.get("headerName").and_then(Value::as_str) else {
            return Err(http_invalid(
                "http.auth.headerName is required for api_key_header",
            ));
        };
        let h = raw_h.trim();
        if h.is_empty() {
            return Err(http_invalid(
                "http.auth.headerName is required for api_key_header",
            ));
        }
        if h.len() > HTTP_MAX_HEADER_NAME_BYTES || !valid_http_header_name(h) {
            return Err(http_invalid(
                "http.auth.headerName must be a valid HTTP header name",
            ));
        }
        if is_forbidden_request_header(&h.to_ascii_lowercase()) {
            return Err(http_invalid(format!(
                "http.auth.headerName {h:?} is controlled by the transport"
            )));
        }
        h
    } else {
        "Authorization"
    };

    for existing in headers.keys() {
        if existing.eq_ignore_ascii_case(header_name) {
            return Err(http_invalid(format!(
                "http.headers must not also set {existing:?} when http.auth is configured"
            )));
        }
    }

    if let Some(raw_hosts) = obj.get("allowedHosts")
        && !raw_hosts.is_null()
    {
        let Some(list) = raw_hosts.as_array() else {
            return Err(http_invalid(
                "http.auth.allowedHosts must be an array of host patterns",
            ));
        };
        let mut items = Vec::with_capacity(list.len());
        for item in list {
            let Some(text) = item.as_str() else {
                return Err(http_invalid(
                    "http.auth.allowedHosts entries must be strings",
                ));
            };
            items.push(text);
        }
        if items.len() > 20 {
            return Err(http_invalid(
                "http.auth.allowedHosts supports at most 20 hosts",
            ));
        }
        for raw_host in items {
            let host = raw_host.trim().to_ascii_lowercase();
            if host.is_empty() || host.len() > 253 || !HOST_PATTERN.is_match(&host) {
                return Err(http_invalid(format!(
                    "http.auth.allowedHosts entry {raw_host:?} is not a valid host pattern"
                )));
            }
            if let Some(suffix) = host.strip_prefix("*.")
                && !registrable_wildcard_suffix(suffix)
            {
                return Err(http_invalid(format!(
                    "http.auth.allowedHosts wildcard {raw_host:?} must be under a registrable domain"
                )));
            }
        }
    }

    Ok(())
}

pub fn resolve_http_node_config(
    config: &Map<String, Value>,
    allow_whole_templates: bool,
) -> Result<(), HttpConfigError> {
    let url_text = match config.get("url").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s,
        _ => {
            return Err(HttpConfigError {
                kind: HttpConfigErrorKind::MissingUrl,
                message: "HTTP node requires config.url".to_owned(),
            });
        }
    };
    if url_text != url_text.trim() || url_text.len() > HTTP_MAX_URL_BYTES {
        return Err(http_invalid(format!(
            "http.url must be trimmed UTF-8 of at most {HTTP_MAX_URL_BYTES} bytes"
        )));
    }
    let contains_template = url_text.contains("{{") && url_text.contains("}}");
    if (!allow_whole_templates || !contains_template) && !parse_absolute_http_url(url_text) {
        return Err(http_invalid(
            "http.url must be an absolute HTTP(S) URL without userinfo or fragments",
        ));
    }

    if let Some(raw) = config.get("method") {
        let Some(method_raw) = raw.as_str() else {
            return Err(http_invalid("http.method must be a string"));
        };
        let method = method_raw.trim();
        if !method.is_empty()
            && !(allow_whole_templates && whole_template_reference(method).is_some())
            && !METHOD_TOKEN_PATTERN.is_match(method)
        {
            return Err(http_invalid(
                "http.method must be a valid HTTP method token",
            ));
        }
    }

    let mut resolved_headers = HashMap::new();
    if let Some(raw) = config.get("headers") {
        if let Some(text) = raw.as_str()
            && allow_whole_templates
            && whole_template_reference(text).is_some()
        {
            // deferred to runtime render
        } else {
            let Some(headers) = raw.as_object() else {
                return Err(http_invalid(
                    "http.headers must be an object with string values",
                ));
            };
            resolved_headers = validate_http_headers(headers)?;
        }
    }

    for (field, min_v, max_v) in [
        ("timeoutMs", 1, HTTP_MAX_TIMEOUT_MS),
        ("maxResponseBytes", 1, HTTP_MAX_RESPONSE_BYTES),
        ("maxRedirects", 0, HTTP_MAX_REDIRECTS),
        (
            "streamPreviewBytes",
            HTTP_MIN_STREAM_PREVIEW,
            HTTP_MAX_STREAM_PREVIEW,
        ),
    ] {
        let Some(raw) = config.get(field) else {
            continue;
        };
        if let Some(text) = raw.as_str()
            && allow_whole_templates
            && whole_template_reference(text).is_some()
        {
            continue;
        }
        if bounded_whole_number(raw, min_v, max_v).is_none() {
            return Err(http_invalid(format!(
                "http.{field} must be an integer between {min_v} and {max_v}"
            )));
        }
    }

    if let Some(raw) = config.get("bodyMode") {
        let Some(mode) = raw.as_str() else {
            return Err(http_invalid("http.bodyMode must be buffer or stream"));
        };
        if !(allow_whole_templates && whole_template_reference(mode).is_some())
            && mode != "buffer"
            && mode != "stream"
        {
            return Err(http_invalid("http.bodyMode must be buffer or stream"));
        }
    }

    if let Some(raw) = config.get("auth")
        && !raw.is_null()
    {
        validate_http_auth_config(raw, &resolved_headers)?;
    }

    Ok(())
}

/* --------------------- Built-in Tool Input Validator ---------------------- */

#[derive(Debug, Clone, Copy)]
pub struct InputValidationOptions {
    pub require_all: bool,
    pub allow_whole_templates: bool,
}

pub fn validate_tool_input_strict(name: &str, input: &Map<String, Value>) -> Result<(), String> {
    validate_tool_input(
        name,
        input,
        InputValidationOptions {
            require_all: true,
            allow_whole_templates: true,
        },
    )
}

pub fn validate_tool_input_partial(name: &str, input: &Map<String, Value>) -> Result<(), String> {
    validate_tool_input(
        name,
        input,
        InputValidationOptions {
            require_all: false,
            allow_whole_templates: true,
        },
    )
}

fn accepted_field_types<'a>(tool_name: &str, field: &'a ToolField) -> &'a [&'a str] {
    match (tool_name, field.name.as_str()) {
        ("github.list_issues", "labels") => &["array", "string"],
        ("github.add_labels", "labels") => &["array"],
        ("slack.post", "blocks") => &["array"],
        ("github.create_issue", "labels") | ("github.create_issue", "assignees") => &["array"],
        ("time.window", "at") => &["string", "number"],
        _ => &[],
    }
}

fn valid_field_value(
    tool_name: &str,
    field: &ToolField,
    value: &Value,
    allow_whole_templates: bool,
) -> bool {
    let union = accepted_field_types(tool_name, field);
    let kinds: Vec<&str> = if union.is_empty() {
        vec![field.kind.as_str()]
    } else {
        union.to_vec()
    };

    if allow_whole_templates
        && let Some(text) = value.as_str()
        && let Some(expr) = whole_template_reference(text)
    {
        let string_only = expr.starts_with("secret.") || expr.starts_with("env.");
        if !string_only {
            return true;
        }
        return kinds
            .iter()
            .any(|k| matches!(*k, "" | "string" | "json" | "unknown"));
    }

    kinds.iter().any(|k| valid_concrete_field_kind(k, value))
}

fn valid_concrete_field_kind(kind: &str, value: &Value) -> bool {
    match kind {
        "" | "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "number" => is_valid_json_number(value),
        "json" | "unknown" => true,
        _ => false,
    }
}

fn expected_field_kind(tool_name: &str, field: &ToolField) -> String {
    let union = accepted_field_types(tool_name, field);
    if union.is_empty() {
        if field.kind.is_empty() {
            "string".to_owned()
        } else {
            field.kind.clone()
        }
    } else {
        union.join(" or ")
    }
}

fn is_deferred_whole_template(value: Option<&Value>, options: InputValidationOptions) -> bool {
    if !options.allow_whole_templates {
        return false;
    }
    value
        .and_then(Value::as_str)
        .and_then(whole_template_reference)
        .is_some()
}

pub fn validate_tool_input(
    name: &str,
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let entries = builtin_catalog_entries();
    let Ok(idx) = entries.binary_search_by(|e| e.name.as_str().cmp(name)) else {
        return Err(format!("Unknown tool: {name}"));
    };
    let def = &entries[idx];

    let mut issues = Vec::new();
    let known: HashSet<&str> = def.input_fields.iter().map(|f| f.name.as_str()).collect();
    for key in input.keys() {
        if !known.contains(key.as_str()) {
            issues.push(format!("{key}: Unsupported field"));
        }
    }
    if options.require_all {
        for req in &def.required {
            if !input.contains_key(req) {
                issues.push(format!("{req}: Required"));
            }
        }
    }
    for field in &def.input_fields {
        let Some(val) = input.get(&field.name) else {
            continue;
        };
        if !valid_field_value(name, field, val, options.allow_whole_templates) {
            issues.push(format!(
                "{}: Expected {}",
                field.name,
                expected_field_kind(name, field)
            ));
        }
    }

    if issues.is_empty()
        && let Err(msg) = validate_tool_semantics(name, input, options)
    {
        issues.push(msg);
    }

    if !issues.is_empty() {
        return Err(format!(
            "Invalid tool input for {name}: {}",
            issues.join(", ")
        ));
    }
    Ok(())
}

fn validate_tool_semantics(
    name: &str,
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    match name {
        "text.uppercase" => validate_text_uppercase(input, options),
        "json.parse" => validate_json_parse(input, options),
        "json.pick" => validate_json_pick(input, options),
        "json.set" => validate_json_set(input, options),
        "json.merge" => validate_json_merge(input, options),
        "csv.parse" => validate_csv_parse(input, options),
        "csv.stringify" => validate_csv_stringify(input, options),
        "csv.filter" => validate_csv_filter(input, options),
        "csv.fetch" => validate_csv_fetch(input, options),
        "http.request" => validate_http_request_tool(input, options),
        "vector.search" => validate_vector_text(input, "query", options),
        "vector.upsert" => validate_vector_upsert(input, options),
        "catalog.lookup" => validate_catalog_lookup(input, options),
        "slack.post" => validate_slack_input(input, options),
        "github.create_issue" => validate_github_issue(input, options),
        "webhook.send" => validate_webhook_input(input, options),
        "github.list_pull_requests" => validate_github_list_prs(input, options),
        "github.get_pull_request" => validate_github_get_pr(input, options),
        "github.list_issues" => validate_github_list_issues(input, options),
        "github.list_commits" => validate_github_list_commits(input, options),
        "github.create_comment" => validate_github_create_comment(input, options),
        "github.add_labels" => validate_github_add_labels(input, options),
        "email.send" => validate_email_input(input, options),
        "sheet.append" => validate_sheet_input(input, options),
        "pdf.generate" => validate_pdf_input(input, options),
        "time.now" => Ok(()),
        "time.window" => validate_time_window(input, options),
        "pagerduty.incident.get" | "pagerduty.incident.acknowledge" => {
            validate_pagerduty_api(input, options)
        }
        "pagerduty.incident.snooze" => validate_pagerduty_snooze(input, options),
        "pagerduty.policy.evaluate" => validate_pagerduty_policy(input, options),
        "pagerduty.outcome.verify" => validate_pagerduty_outcome(input, options),
        "db.schema.describe" => validate_db_schema(input, options),
        "db.query.read" => validate_db_query(input, "read", options),
        "db.query.write" => validate_db_query(input, "write", options),
        "db.query.transaction" => validate_db_transaction(input, options),
        _ => Ok(()),
    }
}

/* --------------------- JSON & Text Tools ---------------------------------- */

const JSON_TOOL_MAX_BYTES: usize = 2 << 20;
const JSON_TOOL_MAX_DEPTH: usize = 64;
const JSON_PATH_MAX_BYTES: usize = 1_024;
const JSON_PATH_MAX_PARTS: usize = 64;

fn is_prototype_key(k: &str) -> bool {
    matches!(k, "__proto__" | "prototype" | "constructor")
}

fn validate_json_tree(value: &Value, depth: usize, reject_prototype: bool) -> Result<(), String> {
    if depth > JSON_TOOL_MAX_DEPTH {
        return Err(format!("JSON nesting exceeds {JSON_TOOL_MAX_DEPTH} levels"));
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if reject_prototype && is_prototype_key(k) {
                    return Err(format!("JSON contains forbidden object key {k}"));
                }
                validate_json_tree(v, depth + 1, reject_prototype)?;
            }
        }
        Value::Array(arr) => {
            for v in arr {
                validate_json_tree(v, depth + 1, reject_prototype)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_bounded_json_value(value: &Value, maximum: usize) -> Result<(), String> {
    let serialized =
        serde_json::to_vec(value).map_err(|_| "value must be valid JSON".to_owned())?;
    if serialized.len() > maximum {
        return Err(format!("JSON value exceeds {maximum} bytes"));
    }
    validate_json_tree(value, 0, true)
}

fn validate_json_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path != path.trim() || path.len() > JSON_PATH_MAX_BYTES {
        return Err(format!(
            "path must be a trimmed non-empty string of at most {JSON_PATH_MAX_BYTES} bytes"
        ));
    }
    let parts: Vec<&str> = path.split('.').collect();
    if parts.len() > JSON_PATH_MAX_PARTS {
        return Err(format!(
            "path must contain at most {JSON_PATH_MAX_PARTS} segments"
        ));
    }
    for part in parts {
        if part.is_empty() {
            return Err("path segments must not be empty".to_owned());
        }
        if is_prototype_key(part) {
            return Err(format!("path contains forbidden segment {part}"));
        }
    }
    Ok(())
}

fn validate_text_uppercase(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get("value") else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let val = raw.as_str().unwrap_or("");
    if val.len() > JSON_TOOL_MAX_BYTES || val.to_uppercase().len() > JSON_TOOL_MAX_BYTES {
        return Err(format!(
            "uppercase input or output exceeds {JSON_TOOL_MAX_BYTES} bytes"
        ));
    }
    Ok(())
}

fn validate_json_parse(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get("value") else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let text = raw.as_str().unwrap_or("");
    if text.len() > JSON_TOOL_MAX_BYTES {
        return Err(format!("JSON text exceeds {JSON_TOOL_MAX_BYTES} bytes"));
    }
    let mut de = serde_json::Deserializer::from_str(text);
    let parsed =
        Value::deserialize(&mut de).map_err(|_| "value must contain valid JSON".to_owned())?;
    if de.end().is_err() {
        return Err("value must contain exactly one JSON document".to_owned());
    }
    validate_json_tree(&parsed, 0, false)
}

use serde::Deserialize;

fn validate_json_pick(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if let Some(raw) = input.get("path")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_json_path(raw.as_str().unwrap_or(""))?;
    }
    if let Some(raw) = input.get("source")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_bounded_json_value(raw, JSON_TOOL_MAX_BYTES)?;
    }
    Ok(())
}

fn set_by_path(source: &Value, path: &str, value: &Value) -> Result<Value, String> {
    validate_json_path(path)?;
    let segments: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Ok(source.clone());
    }
    let mut root = source.as_object().cloned().unwrap_or_default();
    let mut cursor = &mut root;
    for &seg in &segments[..segments.len() - 1] {
        let entry = cursor
            .entry(seg.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        cursor = entry.as_object_mut().expect("object inserted");
    }
    cursor.insert(segments[segments.len() - 1].to_owned(), value.clone());
    Ok(Value::Object(root))
}

fn deep_merge(left: &Map<String, Value>, right: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in left {
        if !is_prototype_key(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in right {
        if is_prototype_key(k) {
            continue;
        }
        if let (Some(Value::Object(lm)), Value::Object(rm)) = (out.get(k), v) {
            out.insert(k.clone(), Value::Object(deep_merge(lm, rm)));
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn validate_json_set(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let path_raw = input.get("path");
    let path_def = is_deferred_whole_template(path_raw, options);
    if let Some(raw) = path_raw
        && !path_def
    {
        validate_json_path(raw.as_str().unwrap_or(""))?;
    }
    let source_raw = input.get("source");
    let source_def = is_deferred_whole_template(source_raw, options);
    if let Some(raw) = source_raw
        && !source_def
    {
        validate_bounded_json_value(raw, JSON_TOOL_MAX_BYTES)
            .map_err(|e| format!("source: {e}"))?;
    }
    let value_raw = input.get("value");
    let value_def = is_deferred_whole_template(value_raw, options);
    if let Some(raw) = value_raw
        && !value_def
    {
        validate_bounded_json_value(raw, JSON_TOOL_MAX_BYTES).map_err(|e| format!("value: {e}"))?;
    }
    if let (Some(p), Some(v)) = (path_raw, value_raw)
        && !path_def
        && !source_def
        && !value_def
    {
        let src = source_raw.unwrap_or(&Value::Null);
        let result = set_by_path(src, p.as_str().unwrap_or(""), v)?;
        validate_bounded_json_value(&result, JSON_TOOL_MAX_BYTES)
            .map_err(|e| format!("result: {e}"))?;
    }
    Ok(())
}

fn validate_json_merge(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let left_raw = input.get("a");
    let right_raw = input.get("b");
    let left_def = is_deferred_whole_template(left_raw, options);
    let right_def = is_deferred_whole_template(right_raw, options);
    if let Some(raw) = left_raw
        && !left_def
    {
        validate_bounded_json_value(raw, JSON_TOOL_MAX_BYTES).map_err(|e| format!("a: {e}"))?;
    }
    if let Some(raw) = right_raw
        && !right_def
    {
        validate_bounded_json_value(raw, JSON_TOOL_MAX_BYTES).map_err(|e| format!("b: {e}"))?;
    }
    if let (Some(Value::Object(l)), Some(Value::Object(r))) = (left_raw, right_raw)
        && !left_def
        && !right_def
    {
        let merged = Value::Object(deep_merge(l, r));
        validate_bounded_json_value(&merged, JSON_TOOL_MAX_BYTES)
            .map_err(|e| format!("result: {e}"))?;
    }
    Ok(())
}

/* --------------------- CSV Tools ------------------------------------------ */

const CSV_BUFFERED_MAX_BYTES: usize = 2 << 20;
const CSV_MAX_ROWS: usize = 10_000;
const CSV_MAX_COLUMNS: usize = 500;
const CSV_MAX_HEADER_RUNES: usize = 120;
const CSV_MAX_CELL_BYTES: usize = 256 << 10;

pub fn resolve_csv_delimiter(input: &Map<String, Value>) -> Result<(u8, bool), String> {
    let Some(raw) = input.get("delimiter") else {
        return Ok((b',', true));
    };
    match raw.as_str() {
        Some(",") => Ok((b',', false)),
        Some(";") => Ok((b';', false)),
        Some("|") => Ok((b'|', false)),
        Some("\t") | Some("\\t") => Ok((b'\t', false)),
        _ => Err(r#"delimiter must be one of "," ";" "|" or "\t""#.to_owned()),
    }
}

fn check_csv_separator(header: &[String]) -> Result<(), String> {
    if header.len() != 1 {
        return Ok(());
    }
    let mut found = "";
    let mut most = 0usize;
    for candidate in [";", "\t"] {
        let count = header[0].matches(candidate).count();
        if count > most {
            found = candidate;
            most = count;
        }
    }
    if most == 0 {
        return Ok(());
    }
    Err(format!(
        r#"CSV header is a single column containing {found:?}; set delimiter to {found:?}, or to "," if the file has one column"#
    ))
}

fn parse_csv_rows_strict(input: &str, delimiter: u8) -> Result<Vec<Vec<String>>, String> {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let bytes = text.as_bytes();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field: Vec<u8> = Vec::new();
    let mut in_quotes = false;
    let mut after_quote = false;
    let mut field_started = false;
    let mut i = 0usize;

    while i < bytes.len() {
        if after_quote {
            let b = bytes[i];
            if b == delimiter {
                if row.len() + 1 >= CSV_MAX_COLUMNS {
                    return Err("CSV row exceeds the column bound".to_owned());
                }
                row.push(String::from_utf8_lossy(&field).into_owned());
                field.clear();
                field_started = false;
                after_quote = false;
                i += 1;
                continue;
            }
            if b == b'\n' || b == b'\r' {
                row.push(String::from_utf8_lossy(&field).into_owned());
                rows.push(std::mem::take(&mut row));
                field.clear();
                field_started = false;
                after_quote = false;
                if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            return Err("CSV contains characters after a closing quote".to_owned());
        }

        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    if field.len() >= CSV_MAX_CELL_BYTES {
                        return Err("CSV field exceeds the size bound".to_owned());
                    }
                    field.push(b'"');
                    i += 2;
                } else {
                    in_quotes = false;
                    after_quote = true;
                    i += 1;
                }
            } else {
                if field.len() >= CSV_MAX_CELL_BYTES {
                    return Err("CSV field exceeds the size bound".to_owned());
                }
                field.push(b);
                i += 1;
            }
            continue;
        }

        if b == b'"' && !field_started {
            in_quotes = true;
            field_started = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            return Err("CSV contains an unescaped quote in an unquoted field".to_owned());
        }
        if b == delimiter {
            if row.len() + 1 >= CSV_MAX_COLUMNS {
                return Err("CSV row exceeds the column bound".to_owned());
            }
            row.push(String::from_utf8_lossy(&field).into_owned());
            field.clear();
            field_started = false;
            i += 1;
            continue;
        }
        if b == b'\n' || b == b'\r' {
            row.push(String::from_utf8_lossy(&field).into_owned());
            rows.push(std::mem::take(&mut row));
            field.clear();
            field_started = false;
            if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if field.len() >= CSV_MAX_CELL_BYTES {
            return Err("CSV field exceeds the size bound".to_owned());
        }
        field.push(b);
        field_started = true;
        i += 1;
    }

    if in_quotes {
        return Err("CSV contains an unterminated quoted field".to_owned());
    }
    if !row.is_empty() || !field.is_empty() || field_started {
        row.push(String::from_utf8_lossy(&field).into_owned());
        rows.push(row);
    }
    Ok(rows)
}

fn validate_csv_header(header: &[String]) -> Result<(), String> {
    if header.is_empty() || header.len() > CSV_MAX_COLUMNS {
        return Err(format!(
            "CSV header must contain 1..{CSV_MAX_COLUMNS} columns"
        ));
    }
    let mut seen = HashSet::with_capacity(header.len());
    for name in header {
        if name.is_empty()
            || name.chars().count() > CSV_MAX_HEADER_RUNES
            || name.contains(['\r', '\n'])
        {
            return Err(format!(
                "CSV header names must be non-empty, single-line, and at most {CSV_MAX_HEADER_RUNES} characters"
            ));
        }
        if !seen.insert(name.as_str()) {
            return Err("CSV header names must be unique".to_owned());
        }
    }
    Ok(())
}

fn validate_parsed_csv_rows(
    rows: &[Vec<String>],
    has_header: bool,
    header_known: bool,
) -> Result<(), String> {
    let mut max_rows = CSV_MAX_ROWS;
    if (has_header && header_known) || !header_known {
        max_rows += 1;
    }
    if rows.len() > max_rows {
        return Err(format!("CSV exceeds {CSV_MAX_ROWS} data rows"));
    }
    if rows.is_empty() {
        return Ok(());
    }
    let width = rows[0].len();
    if width == 0 || width > CSV_MAX_COLUMNS {
        return Err(format!(
            "CSV rows must contain 1..{CSV_MAX_COLUMNS} columns"
        ));
    }
    for (idx, row) in rows.iter().enumerate() {
        if row.len() != width {
            return Err(format!(
                "CSV row {} has {} columns; expected {width}",
                idx + 1,
                row.len()
            ));
        }
    }
    if has_header && header_known {
        validate_csv_header(&rows[0])?;
    }
    Ok(())
}

fn validate_csv_parse(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let delim_def = is_deferred_whole_template(input.get("delimiter"), options);
    let (delimiter, assumed) = if !delim_def {
        resolve_csv_delimiter(input)?
    } else {
        (b',', false)
    };
    let Some(raw) = input.get("value") else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let text = raw.as_str().unwrap_or("");
    if text.len() > CSV_BUFFERED_MAX_BYTES {
        return Err(format!("CSV text exceeds {CSV_BUFFERED_MAX_BYTES} bytes"));
    }
    if delim_def {
        return Ok(());
    }
    let mut has_header = true;
    let mut header_known = true;
    if let Some(raw_h) = input.get("hasHeader") {
        if is_deferred_whole_template(Some(raw_h), options) {
            header_known = false;
        } else {
            has_header = raw_h.as_bool().unwrap_or(true);
        }
    }
    let rows = parse_csv_rows_strict(text, delimiter);
    let res = match &rows {
        Ok(r) => validate_parsed_csv_rows(r, has_header, header_known),
        Err(e) => Err(e.clone()),
    };
    if assumed
        && has_header
        && header_known
        && let Ok(ref r) = rows
        && !r.is_empty()
        && (res.is_err() || !options.allow_whole_templates)
    {
        check_csv_separator(&r[0])?;
    }
    res
}

fn validate_csv_cell(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) => true,
        Value::String(s) => s.len() <= CSV_MAX_CELL_BYTES,
        Value::Number(_) => is_valid_json_number(v),
        _ => false,
    }
}

fn normalize_csv_rows(raw: &Value) -> Result<(&[Value], &'static str), String> {
    let Some(rows) = raw.as_array() else {
        return Err(format!("rows must contain at most {CSV_MAX_ROWS} entries"));
    };
    if rows.len() > CSV_MAX_ROWS {
        return Err(format!("rows must contain at most {CSV_MAX_ROWS} entries"));
    }
    let serialized = serde_json::to_vec(raw)
        .map_err(|_| format!("rows exceed the {CSV_BUFFERED_MAX_BYTES} byte bound"))?;
    if serialized.len() > CSV_BUFFERED_MAX_BYTES {
        return Err(format!(
            "rows exceed the {CSV_BUFFERED_MAX_BYTES} byte bound"
        ));
    }
    let mut kind = "";
    for raw_row in rows {
        if let Some(obj) = raw_row.as_object() {
            if kind == "array" {
                return Err("rows must not mix arrays and objects".to_owned());
            }
            kind = "object";
            if obj.len() > CSV_MAX_COLUMNS {
                return Err(format!(
                    "object rows support at most {CSV_MAX_COLUMNS} columns"
                ));
            }
            let keys: Vec<String> = obj.keys().cloned().collect();
            for val in obj.values() {
                if !validate_csv_cell(val) {
                    return Err("CSV cells must be bounded JSON scalar values".to_owned());
                }
            }
            if !keys.is_empty() {
                validate_csv_header(&keys)?;
            }
            continue;
        }
        let Some(arr) = raw_row.as_array() else {
            return Err(format!(
                "array rows must contain 1..{CSV_MAX_COLUMNS} cells"
            ));
        };
        if arr.is_empty() || arr.len() > CSV_MAX_COLUMNS {
            return Err(format!(
                "array rows must contain 1..{CSV_MAX_COLUMNS} cells"
            ));
        }
        if kind == "object" {
            return Err("rows must not mix arrays and objects".to_owned());
        }
        kind = "array";
        for val in arr {
            if !validate_csv_cell(val) {
                return Err("CSV cells must be bounded JSON scalar values".to_owned());
            }
        }
    }
    Ok((rows.as_slice(), kind))
}

fn validate_csv_stringify(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let rows_raw = input.get("rows");
    let rows_def = is_deferred_whole_template(rows_raw, options);
    let mut rows: &[Value] = &[];
    let mut kind = "";
    if let Some(r) = rows_raw
        && !rows_def
    {
        (rows, kind) = normalize_csv_rows(r)?;
    }

    let header_raw = input.get("header");
    let header_def = is_deferred_whole_template(header_raw, options);
    let mut header: Option<Vec<String>> = None;
    if let Some(h) = header_raw
        && !header_def
    {
        let Some(arr) = h.as_array() else {
            return Err("header must be an array".to_owned());
        };
        let mut names = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err("header entries must be strings".to_owned());
            };
            names.push(s.to_owned());
        }
        validate_csv_header(&names)?;
        header = Some(names);
    }

    if !rows_def {
        match kind {
            "array" if header_raw.is_some() => {
                return Err("header is only valid with object rows".to_owned());
            }
            "object" => {
                if header_raw.is_none() {
                    if options.require_all {
                        return Err("header is required when rows are objects".to_owned());
                    }
                    return Ok(());
                }
                if let Some(ref hdr) = header {
                    let known: HashSet<&str> = hdr.iter().map(String::as_str).collect();
                    for raw_row in rows {
                        if let Some(obj) = raw_row.as_object() {
                            for name in obj.keys() {
                                if !known.contains(name.as_str()) {
                                    return Err(format!(
                                        "object row contains column {name} outside the header"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_csv_filter(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if let Some(raw) = input.get("rows")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let (_, kind) = normalize_csv_rows(raw)?;
        if !kind.is_empty() && kind != "object" {
            return Err("rows must contain only objects".to_owned());
        }
    }
    if let Some(raw) = input.get("where")
        && !is_deferred_whole_template(Some(raw), options)
        && let Some(where_obj) = raw.as_object()
    {
        if where_obj.len() > CSV_MAX_COLUMNS {
            return Err(format!("where supports at most {CSV_MAX_COLUMNS} entries"));
        }
        validate_bounded_json_value(raw, CSV_BUFFERED_MAX_BYTES)
            .map_err(|e| format!("where: {e}"))?;
        for (k, v) in where_obj {
            if k.is_empty() || k.chars().count() > CSV_MAX_HEADER_RUNES || !validate_csv_cell(v) {
                return Err("where must use bounded column names and JSON scalar values".to_owned());
            }
        }
    }
    Ok(())
}

fn validate_csv_fetch(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if let Some(raw) = input.get("url")
        && raw.as_str().unwrap_or("").trim().is_empty()
    {
        return Err("url must be a non-empty string".to_owned());
    }
    let mut http_cfg = Map::new();
    http_cfg.insert(
        "url".to_owned(),
        Value::String("https://example.invalid".to_owned()),
    );
    for (src, dst) in [
        ("url", "url"),
        ("headers", "headers"),
        ("timeoutMs", "timeoutMs"),
        ("maxRedirects", "maxRedirects"),
        ("maxBytes", "maxResponseBytes"),
    ] {
        if let Some(v) = input.get(src) {
            http_cfg.insert(dst.to_owned(), v.clone());
        }
    }
    resolve_http_node_config(&http_cfg, options.allow_whole_templates).map_err(|e| e.message)?;

    for (field, min_v, max_v) in [
        ("sampleRows", 1_i64, 500_i64),
        ("maxBytes", 1_024_i64, 52_428_800_i64),
        ("timeoutMs", 1_000_i64, 120_000_i64),
        ("maxRedirects", 0_i64, 5_i64),
    ] {
        let Some(raw) = input.get(field) else {
            continue;
        };
        if is_deferred_whole_template(Some(raw), options) {
            continue;
        }
        if bounded_whole_number(raw, min_v, max_v).is_none() {
            return Err(format!(
                "{field} must be an integer between {min_v} and {max_v}"
            ));
        }
    }

    if !is_deferred_whole_template(input.get("delimiter"), options) {
        let _ = resolve_csv_delimiter(input)?;
    }

    if let Some(raw) = input.get("filter")
        && !is_deferred_whole_template(Some(raw), options)
        && let Some(filter) = raw.as_object()
    {
        if filter.len() > 100 {
            return Err("filter supports at most 100 entries".to_owned());
        }
        let encoded =
            serde_json::to_vec(filter).map_err(|_| "filter exceeds 65536 bytes".to_owned())?;
        if encoded.len() > 64 << 10 {
            return Err("filter exceeds 65536 bytes".to_owned());
        }
        for (k, v) in filter {
            let Some(val) = v.as_str() else {
                return Err("filter must use bounded column names and string values".to_owned());
            };
            if k.is_empty()
                || k.chars().count() > 120
                || k.contains(['\r', '\n'])
                || val.len() > 64 << 10
            {
                return Err("filter must use bounded column names and string values".to_owned());
            }
        }
    }
    Ok(())
}

fn validate_http_request_tool(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let mut cfg = input.clone();
    if !cfg.contains_key("url") {
        cfg.insert(
            "url".to_owned(),
            Value::String("https://example.invalid".to_owned()),
        );
    }
    resolve_http_node_config(&cfg, options.allow_whole_templates).map_err(|e| e.message)?;
    if let Some(raw) = input.get("body")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let encoded =
            serde_json::to_vec(raw).map_err(|_| "http.body must be valid JSON".to_owned())?;
        if encoded.len() > HTTP_MAX_REQUEST_BODY_BYTES {
            return Err(format!(
                "http.body exceeds {HTTP_MAX_REQUEST_BODY_BYTES} bytes"
            ));
        }
    }
    Ok(())
}

/* --------------------- Vector & Catalog Tools ----------------------------- */

fn validate_vector_text(
    input: &Map<String, Value>,
    field: &str,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get(field) else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let val = raw.as_str().unwrap_or("");
    if val.trim().is_empty() || val.len() > (64 << 10) {
        return Err(format!(
            "{field} must be non-empty and at most {} bytes",
            64 << 10
        ));
    }
    Ok(())
}

fn validate_vector_upsert(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_vector_text(input, "content", options)?;
    if let Some(raw) = input.get("metadata")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_bounded_json_value(raw, 16 << 10).map_err(|e| format!("metadata: {e}"))?;
    }
    Ok(())
}

fn validate_catalog_lookup(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if let Some(raw) = input.get("type")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_catalog_slug("slug", raw.as_str().unwrap_or(""))
            .map_err(|e| format!("type: {e}"))?;
    }
    if let Some(raw) = input.get("key")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_catalog_key(raw.as_str().unwrap_or("")).map_err(|e| format!("key: {e}"))?;
    }
    if let Some(raw) = input.get("fallbackKey")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let k = raw.as_str().unwrap_or("");
        if !k.is_empty() {
            validate_catalog_key(k).map_err(|e| format!("fallbackKey: {e}"))?;
        }
    }
    if let Some(raw) = input.get("path")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_catalog_path(raw.as_str().unwrap_or("")).map_err(|e| format!("path: {e}"))?;
    }
    if let Some(raw) = input.get("default")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_bounded_json_value(raw, 16 << 10).map_err(|e| format!("default: {e}"))?;
    }
    Ok(())
}

/* --------------------- Integration, GitHub, Email, Sheet, PDF ------------- */

static GITHUB_PATH_SEGMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+$").expect("valid gh seg"));
static EMAIL_METADATA_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").expect("valid email meta key"));
static PDF_PLACEHOLDER_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").expect("valid pdf var name"));
static PDF_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([A-Za-z0-9_.-]{1,64})\s*\}\}").expect("valid pdf ph"));

const INTEGRATION_CRED_MAX_RUNES: usize = 200;
const INTEGRATION_PAYLOAD_MAX_BYTES: usize = 256 << 10;
const GITHUB_BODY_MAX_RUNES: usize = 65_536;
const GITHUB_MAX_NUMBER: i64 = 1_000_000_000;

fn validate_trimmed_ident(
    input: &Map<String, Value>,
    field: &str,
    max_runes: usize,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get(field) else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let val = raw.as_str().unwrap_or("");
    if val.is_empty() || val != val.trim() || val.chars().count() > max_runes {
        return Err(format!(
            "{field} must be a trimmed 1..{max_runes} character string"
        ));
    }
    Ok(())
}

fn validate_github_string_list(
    input: &Map<String, Value>,
    field: &str,
    maximum: usize,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get(field) else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let Some(items) = raw.as_array() else {
        return Err(format!("{field} must contain at most {maximum} strings"));
    };
    if items.len() > maximum {
        return Err(format!("{field} must contain at most {maximum} strings"));
    }
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        let Some(val) = item.as_str() else {
            return Err(format!(
                "{field} entries must be trimmed 1..100 character strings"
            ));
        };
        if val.is_empty() || val != val.trim() || val.chars().count() > 100 {
            return Err(format!(
                "{field} entries must be trimmed 1..100 character strings"
            ));
        }
        if !seen.insert(val.to_ascii_lowercase()) {
            return Err(format!("{field} entries must be unique case-insensitively"));
        }
    }
    Ok(())
}

fn validate_slack_input(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_trimmed_ident(input, "credential", INTEGRATION_CRED_MAX_RUNES, options)?;
    let text_raw = input.get("text");
    let blocks_raw = input.get("blocks");
    let mut text_pot = is_deferred_whole_template(text_raw, options);
    let mut blocks_pot = is_deferred_whole_template(blocks_raw, options);

    if let Some(raw) = text_raw
        && !text_pot
    {
        let text = raw.as_str().unwrap_or("");
        if text.len() > 40_000 {
            return Err("text exceeds 40000 bytes".to_owned());
        }
        text_pot = !text.trim().is_empty();
    }
    if let Some(raw) = blocks_raw
        && !blocks_pot
    {
        let Some(blocks) = raw.as_array() else {
            return Err("blocks must contain at most 50 objects".to_owned());
        };
        if blocks.len() > 50 {
            return Err("blocks must contain at most 50 objects".to_owned());
        }
        if blocks.iter().any(|b| !b.is_object()) {
            return Err("blocks must contain only objects".to_owned());
        }
        let encoded = serde_json::to_vec(raw).unwrap_or_default();
        if encoded.len() > INTEGRATION_PAYLOAD_MAX_BYTES {
            return Err(format!(
                "blocks exceed {INTEGRATION_PAYLOAD_MAX_BYTES} bytes"
            ));
        }
        blocks_pot = !blocks.is_empty();
    }
    if !text_pot
        && !blocks_pot
        && (options.require_all || text_raw.is_some() || blocks_raw.is_some())
    {
        return Err("text or non-empty blocks is required".to_owned());
    }
    if !is_deferred_whole_template(text_raw, options)
        && !is_deferred_whole_template(blocks_raw, options)
    {
        let mut payload = Map::new();
        if let Some(v) = text_raw {
            payload.insert("text".to_owned(), v.clone());
        }
        if let Some(v) = blocks_raw {
            payload.insert("blocks".to_owned(), v.clone());
        }
        let encoded = serde_json::to_vec(&payload).unwrap_or_default();
        if encoded.len() > INTEGRATION_PAYLOAD_MAX_BYTES {
            return Err(format!(
                "message payload exceeds {INTEGRATION_PAYLOAD_MAX_BYTES} bytes"
            ));
        }
    }
    Ok(())
}

fn validate_github_owner_repo(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    for field in ["owner", "repo"] {
        validate_trimmed_ident(input, field, 100, options)?;
        if let Some(raw) = input.get(field)
            && !is_deferred_whole_template(Some(raw), options)
        {
            let v = raw.as_str().unwrap_or("");
            if !GITHUB_PATH_SEGMENT.is_match(v) || v == "." || v == ".." {
                return Err(format!("{field} must be a URL-safe GitHub path segment"));
            }
        }
    }
    Ok(())
}

fn validate_github_repo_target(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_trimmed_ident(input, "credential", 120, options)?;
    validate_github_owner_repo(input, options)
}

fn validate_github_pos_int(
    input: &Map<String, Value>,
    field: &str,
    max_val: i64,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get(field) else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    if bounded_whole_number(raw, 1, max_val).is_none() {
        return Err(format!(
            "{field} must be an integer between 1 and {max_val}"
        ));
    }
    Ok(())
}

fn validate_github_state(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get("state") else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    match raw.as_str() {
        Some("open" | "closed" | "all") => Ok(()),
        _ => Err("state must be one of: open, closed, all".to_owned()),
    }
}

fn validate_github_rfc3339(
    input: &Map<String, Value>,
    field: &str,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get(field) else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let val = raw.as_str().unwrap_or("");
    if val.is_empty()
        || val != val.trim()
        || val.contains(['\r', '\n'])
        || DateTime::parse_from_rfc3339(val).is_err()
    {
        return Err(format!("{field} must be an RFC3339 timestamp"));
    }
    Ok(())
}

fn validate_github_ref(
    input: &Map<String, Value>,
    field: &str,
    options: InputValidationOptions,
) -> Result<(), String> {
    let Some(raw) = input.get(field) else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let val = raw.as_str().unwrap_or("");
    if val.is_empty()
        || val != val.trim()
        || val.chars().count() > 200
        || val.contains(['\r', '\n', ' ', '\t'])
    {
        return Err(format!(
            "{field} must be a trimmed non-empty ref without whitespace"
        ));
    }
    Ok(())
}

fn validate_github_issue(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_trimmed_ident(input, "credential", INTEGRATION_CRED_MAX_RUNES, options)?;
    validate_github_owner_repo(input, options)?;
    validate_trimmed_ident(input, "title", 256, options)?;
    if let Some(raw) = input.get("title")
        && !is_deferred_whole_template(Some(raw), options)
        && raw.as_str().unwrap_or("").contains(['\r', '\n'])
    {
        return Err("title must be single-line".to_owned());
    }
    if let Some(raw) = input.get("body")
        && !is_deferred_whole_template(Some(raw), options)
        && raw.as_str().unwrap_or("").chars().count() > GITHUB_BODY_MAX_RUNES
    {
        return Err(format!("body exceeds {GITHUB_BODY_MAX_RUNES} characters"));
    }
    validate_github_string_list(input, "labels", 50, options)?;
    validate_github_string_list(input, "assignees", 10, options)
}

fn validate_github_list_prs(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_github_repo_target(input, options)?;
    validate_github_state(input, options)?;
    validate_github_ref(input, "base", options)?;
    validate_github_ref(input, "head", options)?;
    validate_github_pos_int(input, "perPage", 100, options)?;
    validate_github_pos_int(input, "page", 1000, options)
}

fn validate_github_get_pr(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_github_repo_target(input, options)?;
    validate_github_pos_int(input, "pullNumber", GITHUB_MAX_NUMBER, options)
}

fn validate_github_list_issues(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_github_repo_target(input, options)?;
    validate_github_state(input, options)?;
    if let Some(raw) = input.get("labels")
        && !is_deferred_whole_template(Some(raw), options)
    {
        if let Some(s) = raw.as_str() {
            if s.trim().is_empty() || s.chars().count() > 500 || s.contains(['\r', '\n']) {
                return Err(
                    "labels must be a non-empty comma-separated string or array of label names"
                        .to_owned(),
                );
            }
        } else {
            validate_github_string_list(input, "labels", 50, options)?;
        }
    }
    validate_github_rfc3339(input, "since", options)?;
    validate_github_pos_int(input, "perPage", 100, options)?;
    validate_github_pos_int(input, "page", 1000, options)
}

fn validate_github_list_commits(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_github_repo_target(input, options)?;
    validate_github_ref(input, "sha", options)?;
    validate_github_rfc3339(input, "since", options)?;
    validate_github_rfc3339(input, "until", options)?;
    validate_github_pos_int(input, "perPage", 100, options)?;
    validate_github_pos_int(input, "page", 1000, options)
}

fn validate_github_create_comment(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_github_repo_target(input, options)?;
    validate_github_pos_int(input, "issueNumber", GITHUB_MAX_NUMBER, options)?;
    if let Some(raw) = input.get("body")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let body = raw.as_str().unwrap_or("");
        if body.trim().is_empty() || body.chars().count() > GITHUB_BODY_MAX_RUNES {
            return Err(format!(
                "body must be a non-empty string of at most {GITHUB_BODY_MAX_RUNES} characters"
            ));
        }
    }
    Ok(())
}

fn validate_github_add_labels(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_github_repo_target(input, options)?;
    validate_github_pos_int(input, "issueNumber", GITHUB_MAX_NUMBER, options)?;
    validate_github_string_list(input, "labels", 50, options)?;
    if let Some(raw) = input.get("labels")
        && !is_deferred_whole_template(Some(raw), options)
        && raw.as_array().is_some_and(Vec::is_empty)
    {
        return Err("labels must contain at least one label".to_owned());
    }
    Ok(())
}

fn validate_webhook_input(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_trimmed_ident(input, "credential", INTEGRATION_CRED_MAX_RUNES, options)?;
    if let Some(raw) = input.get("url")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let val = raw.as_str().unwrap_or("");
        if val.is_empty()
            || val != val.trim()
            || val.len() > HTTP_MAX_URL_BYTES
            || !parse_absolute_http_url(val)
        {
            return Err(format!(
                "url must be an absolute HTTP(S) URL of at most {HTTP_MAX_URL_BYTES} bytes"
            ));
        }
    }
    if let Some(raw) = input.get("payload")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let encoded = serde_json::to_vec(raw).unwrap_or_default();
        if encoded.len() > INTEGRATION_PAYLOAD_MAX_BYTES {
            return Err(format!(
                "payload exceeds {INTEGRATION_PAYLOAD_MAX_BYTES} bytes"
            ));
        }
    }
    let mut sig_name = "x-janusly-signature".to_owned();
    if let Some(raw) = input.get("signatureHeader")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let val = raw.as_str().unwrap_or("");
        if val.is_empty() || val != val.trim() || val.len() > 60 || !valid_http_header_name(val) {
            return Err("signatureHeader must be a valid 1..60 byte HTTP header name".to_owned());
        }
        sig_name = val.to_ascii_lowercase();
        if is_forbidden_webhook_header(&sig_name) {
            return Err("signatureHeader uses a reserved HTTP header".to_owned());
        }
    }
    if let Some(raw) = input.get("headers")
        && !is_deferred_whole_template(Some(raw), options)
        && let Some(headers) = raw.as_object()
    {
        if headers.len() > 10 {
            return Err("headers supports at most 10 entries".to_owned());
        }
        let mut seen = HashSet::with_capacity(headers.len());
        for (k, raw_v) in headers {
            let Some(v) = raw_v.as_str() else {
                return Err(
                    "headers must use valid names and values bounded to 60/200 bytes".to_owned(),
                );
            };
            let lower = k.to_ascii_lowercase();
            if k.is_empty()
                || v.is_empty()
                || k.len() > 60
                || v.len() > 200
                || !valid_http_header_name(k)
                || !valid_http_header_value(v)
            {
                return Err(
                    "headers must use valid names and values bounded to 60/200 bytes".to_owned(),
                );
            }
            if is_forbidden_webhook_header(&lower) || lower == sig_name {
                return Err("headers cannot override reserved or signature headers".to_owned());
            }
            if !seen.insert(lower) {
                return Err("headers must be unique case-insensitively".to_owned());
            }
        }
    }
    Ok(())
}

fn valid_simple_email(value: &str, max_bytes: usize) -> bool {
    if value.is_empty()
        || value != value.trim()
        || value.len() > max_bytes
        || value.contains(['\r', '\n', ' ', '\t', '<', '>', ','])
    {
        return false;
    }
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && !domain.contains('@')
}

fn validate_email_input(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    for field in ["to", "from"] {
        if let Some(raw) = input.get(field)
            && !is_deferred_whole_template(Some(raw), options)
            && !valid_simple_email(raw.as_str().unwrap_or(""), 320)
        {
            return Err(format!(
                "{field} must be one valid email address of at most 320 bytes"
            ));
        }
    }
    if let Some(raw) = input.get("credential")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let c = raw.as_str().unwrap_or("");
        if c.is_empty() || c != c.trim() || c.chars().count() > 120 || c.contains(['\r', '\n']) {
            return Err(
                "credential must be a trimmed non-empty string of at most 120 characters"
                    .to_owned(),
            );
        }
    }
    if let Some(raw) = input.get("subject")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let s = raw.as_str().unwrap_or("");
        if s.trim().is_empty() || s.len() > 998 || s.contains(['\r', '\n']) {
            return Err("subject must be non-empty, single-line, and at most 998 bytes".to_owned());
        }
    }
    let text_raw = input.get("text");
    let html_raw = input.get("html");
    let mut text_pot = is_deferred_whole_template(text_raw, options);
    let mut html_pot = is_deferred_whole_template(html_raw, options);
    if let Some(raw) = text_raw
        && !text_pot
    {
        let t = raw.as_str().unwrap_or("");
        if t.len() > 200_000 {
            return Err("text exceeds 200000 bytes".to_owned());
        }
        text_pot = !t.trim().is_empty();
    }
    if let Some(raw) = html_raw
        && !html_pot
    {
        let h = raw.as_str().unwrap_or("");
        if h.len() > 500_000 {
            return Err("html exceeds 500000 bytes".to_owned());
        }
        html_pot = !h.trim().is_empty();
    }
    if !text_pot && !html_pot && (options.require_all || text_raw.is_some() || html_raw.is_some()) {
        return Err("text or html is required".to_owned());
    }
    if let Some(raw) = input.get("metadata")
        && !is_deferred_whole_template(Some(raw), options)
        && let Some(meta) = raw.as_object()
    {
        if meta.len() > 20 {
            return Err("metadata supports at most 20 entries".to_owned());
        }
        for (k, raw_v) in meta {
            let Some(v) = raw_v.as_str() else {
                return Err("metadata must use safe 1..64 byte keys and trimmed single-line string values of at most 256 characters".to_owned());
            };
            if !EMAIL_METADATA_KEY.is_match(k)
                || v.is_empty()
                || v != v.trim()
                || v.chars().count() > 256
                || v.contains(['\r', '\n'])
            {
                return Err("metadata must use safe 1..64 byte keys and trimmed single-line string values of at most 256 characters".to_owned());
            }
        }
    }
    Ok(())
}

fn validate_safe_base_name(field: &str, name: &str) -> Result<(), String> {
    if name.is_empty()
        || name != name.trim()
        || name == "."
        || name == ".."
        || name.contains("..")
        || name.contains(['/', '\\'])
        || name.len() > 512
        || name.chars().count() > 128
    {
        return Err(format!(
            "{field} must be a safe base name of at most 128 characters"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters"));
    }
    Ok(())
}

fn validate_sheet_cell(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) => true,
        Value::String(s) => s.len() <= (64 << 10),
        Value::Number(_) => is_valid_json_number(v),
        _ => false,
    }
}

fn validate_sheet_header(header: &[String]) -> Result<(), String> {
    if header.is_empty() || header.len() > 200 {
        return Err("sheet.append header must contain 1 to 200 columns".to_owned());
    }
    let mut seen = HashSet::with_capacity(header.len());
    for name in header {
        if name.is_empty()
            || name != name.trim()
            || name.chars().count() > 120
            || name.contains(['\r', '\n'])
        {
            return Err(
                "sheet.append header names must be non-empty, single-line, and at most 120 characters"
                    .to_owned(),
            );
        }
        if !seen.insert(name.as_str()) {
            return Err("sheet.append header names must be unique".to_owned());
        }
    }
    Ok(())
}

fn validate_sheet_input(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if let Some(raw) = input.get("name")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_safe_base_name("name", raw.as_str().unwrap_or(""))?;
    }
    let rows_raw = input.get("rows");
    let rows_def = is_deferred_whole_template(rows_raw, options);
    let mut rows: Option<&[Value]> = None;
    if let Some(r) = rows_raw
        && !rows_def
    {
        let Some(arr) = r.as_array() else {
            return Err("rows must contain 1..1000 arrays or objects".to_owned());
        };
        if arr.is_empty() || arr.len() > 1000 {
            return Err("rows must contain 1..1000 arrays or objects".to_owned());
        }
        if serde_json::to_vec(r).map_or(true, |b| b.len() > (4 << 20)) {
            return Err(format!("rows exceed the {} byte input bound", 4 << 20));
        }
        for raw_row in arr {
            match raw_row {
                Value::Object(obj) => {
                    if obj.is_empty() || obj.len() > 200 {
                        return Err("object rows must contain 1..200 columns".to_owned());
                    }
                    let keys: Vec<String> = obj.keys().cloned().collect();
                    if let Err(msg) = validate_sheet_header(&keys) {
                        return Err(format!("object row keys are invalid: {msg}"));
                    }
                    for v in obj.values() {
                        if !validate_sheet_cell(v) {
                            return Err(format!(
                                "cells must be JSON scalar values bounded to {} bytes",
                                64 << 10
                            ));
                        }
                    }
                }
                Value::Array(cells) => {
                    if cells.is_empty() || cells.len() > 200 {
                        return Err("array rows must contain 1..200 cells".to_owned());
                    }
                    for v in cells {
                        if !validate_sheet_cell(v) {
                            return Err(format!(
                                "cells must be JSON scalar values bounded to {} bytes",
                                64 << 10
                            ));
                        }
                    }
                }
                _ => return Err("array rows must contain 1..200 cells".to_owned()),
            }
        }
        rows = Some(arr.as_slice());
    }
    let header_raw = input.get("header");
    let header_def = is_deferred_whole_template(header_raw, options);
    let mut header: Option<Vec<String>> = None;
    if let Some(h) = header_raw
        && !header_def
    {
        let Some(arr) = h.as_array() else {
            return Err("sheet.append header must contain 1 to 200 strings".to_owned());
        };
        if arr.is_empty() || arr.len() > 200 {
            return Err("sheet.append header must contain 1 to 200 strings".to_owned());
        }
        let mut names = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err("sheet.append header must contain only strings".to_owned());
            };
            if s != s.trim() {
                return Err("sheet.append header names must be trimmed".to_owned());
            }
            names.push(s.to_owned());
        }
        validate_sheet_header(&names)?;
        header = Some(names);
    }
    if let (Some(rows), Some(hdr)) = (rows, header) {
        let known: HashSet<&str> = hdr.iter().map(String::as_str).collect();
        for raw_row in rows {
            match raw_row {
                Value::Object(obj) => {
                    if obj.keys().any(|k| !known.contains(k.as_str())) {
                        return Err(
                            "sheet.append object row contains columns outside the sheet header"
                                .to_owned(),
                        );
                    }
                }
                Value::Array(cells) => {
                    if cells.len() > hdr.len() {
                        return Err(
                            "sheet.append row has more cells than the sheet has columns".to_owned()
                        );
                    }
                }
                _ => return Err("sheet.append rows must contain only objects or arrays".to_owned()),
            }
        }
    }
    Ok(())
}

fn validate_pdf_input(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    let tpl_raw = input.get("template");
    let tpl_def = is_deferred_whole_template(tpl_raw, options);
    if let Some(raw) = tpl_raw
        && !tpl_def
    {
        let tpl = raw.as_str().unwrap_or("");
        if tpl.trim().is_empty() || tpl.len() > 200_000 {
            return Err("template must be non-empty and at most 200000 bytes".to_owned());
        }
    }
    if let Some(raw) = input.get("format")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let f = raw.as_str().unwrap_or("");
        if f != "markdown" && f != "html" {
            return Err("format must be markdown or html".to_owned());
        }
    }
    if let Some(raw) = input.get("filename")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_safe_base_name("filename", raw.as_str().unwrap_or(""))?;
    }
    let vars_raw = input.get("variables");
    let vars_def = is_deferred_whole_template(vars_raw, options);
    let mut vars: HashMap<String, String> = HashMap::new();
    if let Some(raw) = vars_raw
        && !vars_def
        && !raw.is_null()
    {
        let Some(obj) = raw.as_object() else {
            return Err("variables must be an object with at most 50 entries".to_owned());
        };
        if obj.len() > 50 {
            return Err("variables must be an object with at most 50 entries".to_owned());
        }
        if serde_json::to_vec(raw).map_or(true, |b| b.len() > (64 << 10)) {
            return Err(format!("variables exceed {} bytes", 64 << 10));
        }
        for (k, v) in obj {
            if !PDF_PLACEHOLDER_NAME.is_match(k) {
                return Err(format!(
                    "variable names must match {}",
                    PDF_PLACEHOLDER_NAME.as_str()
                ));
            }
            let text = match v {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) if is_valid_json_number(v) => n.to_string(),
                _ => return Err("variable values must be bounded JSON scalar values".to_owned()),
            };
            if text.len() > (16 << 10) {
                return Err("variable values must be bounded JSON scalar values".to_owned());
            }
            vars.insert(k.clone(), text);
        }
    }
    if let Some(raw) = tpl_raw
        && !tpl_def
        && !vars_def
    {
        let tpl = raw.as_str().unwrap_or("");
        let max_expanded = 1 << 20;
        let mut total = 0usize;
        let mut last = 0usize;
        for caps in PDF_PLACEHOLDER.captures_iter(tpl) {
            let whole = caps.get(0).expect("match");
            let name = caps.get(1).expect("name").as_str();
            total += whole.start() - last;
            let repl_len = vars.get(name).map_or(whole.len(), String::len);
            total += repl_len;
            if total > max_expanded {
                return Err(format!("expanded template exceeds {max_expanded} bytes"));
            }
            last = whole.end();
        }
        total += tpl.len() - last;
        if total > max_expanded {
            return Err(format!("expanded template exceeds {max_expanded} bytes"));
        }
    }
    Ok(())
}

/* --------------------- Time Window & PagerDuty Tools ---------------------- */

pub fn parse_local_minute(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.len() != 5 || s.as_bytes()[2] != b':' {
        return None;
    }
    let h: u32 = s[0..2].parse().ok()?;
    let m: u32 = s[3..5].parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

fn validate_iana_tz(raw: &str) -> Option<Tz> {
    raw.parse::<Tz>().ok()
}

fn parse_epoch_value(value: &Value) -> Result<(), String> {
    if bounded_whole_number(value, -62_135_596_800_000, 253_402_300_799_999).is_some() {
        return Ok(());
    }
    if let Some(s) = value.as_str() {
        if DateTime::parse_from_rfc3339(s).is_ok()
            || DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z").is_ok()
            || NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        {
            return Ok(());
        }
        return Err(format!("Invalid date/time: {s}"));
    }
    Err(format!("Invalid date/time: {value}"))
}

fn validate_pagerduty_windows(raw: &Value, options: InputValidationOptions) -> bool {
    if is_deferred_whole_template(Some(raw), options) {
        return true;
    }
    let Some(items) = raw.as_array() else {
        return false;
    };
    if items.is_empty() || items.len() > 14 {
        return false;
    }
    for item in items {
        let Some(entry) = item.as_object() else {
            return false;
        };
        let Some(raw_days) = entry.get("days") else {
            return false;
        };
        if !is_deferred_whole_template(Some(raw_days), options) {
            let Some(days) = raw_days.as_array() else {
                return false;
            };
            if days.is_empty() || days.len() > 7 {
                return false;
            }
            let mut seen = HashSet::with_capacity(days.len());
            for rd in days {
                if is_deferred_whole_template(Some(rd), options) {
                    continue;
                }
                let Some(d) = bounded_whole_number(rd, 0, 6) else {
                    return false;
                };
                if !seen.insert(d) {
                    return false;
                }
            }
        }
        let (Some(sr), Some(er)) = (entry.get("start"), entry.get("end")) else {
            return false;
        };
        let s_def = is_deferred_whole_template(Some(sr), options);
        let e_def = is_deferred_whole_template(Some(er), options);
        let sm = if s_def {
            Some(0)
        } else {
            sr.as_str().and_then(parse_local_minute)
        };
        let em = if e_def {
            Some(1)
        } else {
            er.as_str().and_then(parse_local_minute)
        };
        let (Some(sm), Some(em)) = (sm, em) else {
            return false;
        };
        if !s_def && !e_def && sm == em {
            return false;
        }
    }
    true
}

fn validate_time_window(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if !options.allow_whole_templates {
        return Ok(());
    }
    if let Some(raw) = input.get("timeZone")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let val = raw.as_str().unwrap_or("");
        if val.is_empty() || val != val.trim() {
            return Err("timeZone must be a canonical IANA time zone".to_owned());
        }
        if validate_iana_tz(val).is_none() {
            return Err(format!("Invalid IANA time zone: {val}"));
        }
    }
    if let Some(raw) = input.get("windows")
        && !validate_pagerduty_windows(raw, options)
    {
        return Err("time.window requires 1..14 valid, unambiguous windows".to_owned());
    }
    if let Some(raw) = input.get("at")
        && !raw.is_null()
        && !is_deferred_whole_template(Some(raw), options)
    {
        parse_epoch_value(raw)?;
    }
    Ok(())
}

fn validate_pagerduty_api(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if let Some(raw) = input.get("credential")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        if v.trim().is_empty() || v.len() > 300 || v.trim() != v {
            return Err(
                "credential must be a canonical non-empty identifier of at most 300 bytes"
                    .to_owned(),
            );
        }
    }
    if let Some(raw) = input.get("incidentId")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        let safe_segment = !v.is_empty()
            && v.len() <= 300
            && v != "."
            && v != ".."
            && !v.contains("..")
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !safe_segment {
            return Err(
                "incidentId must be a safe path segment (ASCII letters, digits, '-', '_', '.')"
                    .to_owned(),
            );
        }
    }
    if let Some(raw) = input.get("requesterEmail")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        if !valid_simple_email(v, 320) {
            return Err("requesterEmail must be a valid single-line email address".to_owned());
        }
    }
    if let Some(raw) = input.get("region")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        if v != "us" && v != "eu" {
            return Err("region must be us or eu".to_owned());
        }
    }
    if let Some(raw) = input.get("rateLimitPerMin")
        && !is_deferred_whole_template(Some(raw), options)
        && bounded_whole_number(raw, 1, 10_000).is_none()
    {
        return Err("rateLimitPerMin must be an integer between 1 and 10000".to_owned());
    }
    Ok(())
}

fn validate_pagerduty_snooze(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_pagerduty_api(input, options)?;
    if let Some(raw) = input.get("durationSeconds")
        && !is_deferred_whole_template(Some(raw), options)
        && bounded_whole_number(raw, 60, 604_800).is_none()
    {
        return Err("durationSeconds must be an integer between 60 and 604800".to_owned());
    }
    Ok(())
}

fn validate_pagerduty_string_list(
    raw: &Value,
    options: InputValidationOptions,
    allowed: Option<&dyn Fn(&str) -> bool>,
) -> bool {
    if is_deferred_whole_template(Some(raw), options) {
        return true;
    }
    let Some(items) = raw.as_array() else {
        return false;
    };
    if items.len() > 100 {
        return false;
    }
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        if is_deferred_whole_template(Some(item), options) {
            continue;
        }
        let Some(v) = item.as_str() else {
            return false;
        };
        if v.is_empty()
            || v != v.trim()
            || v.len() > 300
            || !seen.insert(v)
            || allowed.is_some_and(|f| !f(v))
        {
            return false;
        }
    }
    true
}

fn valid_projected_pagerduty_incident(record: &Map<String, Value>) -> bool {
    let id = record.get("id").and_then(Value::as_str).unwrap_or("");
    let status = record.get("status").and_then(Value::as_str).unwrap_or("");
    let Some(users) = record.get("assignedUserIds").and_then(Value::as_array) else {
        return false;
    };
    if id.is_empty()
        || id.len() > 300
        || !matches!(status, "triggered" | "acknowledged" | "resolved")
        || users.len() > 100
    {
        return false;
    }
    for u in users {
        let Some(s) = u.as_str() else {
            return false;
        };
        if s.is_empty() || s.len() > 300 {
            return false;
        }
    }
    true
}

fn validate_pagerduty_policy(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if !options.allow_whole_templates {
        return Ok(());
    }
    for field in ["eventType", "pagerDutyUserId"] {
        if let Some(raw) = input.get(field)
            && !is_deferred_whole_template(Some(raw), options)
        {
            let v = raw.as_str().unwrap_or("");
            if v.is_empty() || v != v.trim() || v.len() > 300 {
                return Err(format!("{field} must be a canonical non-empty identifier"));
            }
        }
    }
    if let Some(raw) = input.get("snoozeSeconds")
        && !is_deferred_whole_template(Some(raw), options)
        && bounded_whole_number(raw, 60, 604_800).is_none()
    {
        return Err("snoozeSeconds must be an integer between 60 and 604800".to_owned());
    }
    let mut tz: Option<Tz> = None;
    if let Some(raw) = input.get("timeZone")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        if v.is_empty() || v != v.trim() {
            return Err("timeZone must be a canonical IANA time zone".to_owned());
        }
        tz = validate_iana_tz(v);
        if tz.is_none() {
            return Err("timeZone must be a valid IANA time zone".to_owned());
        }
    }
    if let Some(raw) = input.get("workingHours")
        && !validate_pagerduty_windows(raw, options)
    {
        return Err("workingHours must contain 1..14 valid, unambiguous local windows".to_owned());
    }
    if let Some(raw) = input.get("windowMode")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        if v != "outside" && v != "inside" {
            return Err("windowMode must be outside or inside".to_owned());
        }
    }
    if let Some(raw) = input.get("serviceIds")
        && !validate_pagerduty_string_list(raw, options, None)
    {
        return Err("serviceIds must be a bounded list of unique supported identifiers".to_owned());
    }
    if let Some(raw) = input.get("urgencies")
        && !validate_pagerduty_string_list(raw, options, Some(&|v| matches!(v, "high" | "low")))
    {
        return Err("urgencies must be a bounded list of unique supported identifiers".to_owned());
    }
    if let Some(raw) = input.get("actionableEventTypes")
        && !validate_pagerduty_string_list(
            raw,
            options,
            Some(&|v| {
                matches!(
                    v,
                    "incident.triggered"
                        | "incident.reassigned"
                        | "incident.escalated"
                        | "incident.reopened"
                )
            }),
        )
    {
        return Err(
            "actionableEventTypes must be a bounded list of unique supported identifiers"
                .to_owned(),
        );
    }

    let mut times: HashMap<&str, DateTime<Utc>> = HashMap::new();
    for field in ["occurredAt", "receivedAt", "evaluatedAt"] {
        if let Some(raw) = input.get(field)
            && !is_deferred_whole_template(Some(raw), options)
        {
            let v = raw.as_str().unwrap_or("");
            let parsed =
                DateTime::parse_from_rfc3339(v).map_err(|_| format!("{field} must be RFC3339"))?;
            times.insert(field, parsed.with_timezone(&Utc));
        }
    }
    if let (Some(occ), Some(rec)) = (times.get("occurredAt"), times.get("receivedAt"))
        && rec < occ
    {
        return Err("receivedAt must not precede occurredAt".to_owned());
    }
    if let (Some(rec), Some(ev)) = (times.get("receivedAt"), times.get("evaluatedAt"))
        && ev < rec
    {
        return Err("evaluatedAt must not precede receivedAt".to_owned());
    }

    let from_raw = input.get("activeFrom");
    let until_raw = input.get("activeUntil");
    if options.require_all && (from_raw.is_some() != until_raw.is_some()) {
        return Err("activeFrom and activeUntil must be supplied together".to_owned());
    }
    if let (Some(fr), Some(ur)) = (from_raw, until_raw)
        && !is_deferred_whole_template(Some(fr), options)
        && !is_deferred_whole_template(Some(ur), options)
    {
        let from = DateTime::parse_from_rfc3339(fr.as_str().unwrap_or(""))
            .map_err(|_| {
                "activeFrom and activeUntil must form an increasing RFC3339 interval".to_owned()
            })?
            .with_timezone(&Utc);
        let until = DateTime::parse_from_rfc3339(ur.as_str().unwrap_or(""))
            .map_err(|_| {
                "activeFrom and activeUntil must form an increasing RFC3339 interval".to_owned()
            })?
            .with_timezone(&Utc);
        if until <= from {
            return Err(
                "activeFrom and activeUntil must form an increasing RFC3339 interval".to_owned(),
            );
        }
        if let Some(zone) = tz {
            let local_from = from.with_timezone(&zone);
            let local_until = until.with_timezone(&zone);
            if local_until > local_from + ChronoDuration::days(31) {
                return Err("active period must not exceed 31 local calendar days".to_owned());
            }
        }
    }
    if let Some(raw) = input.get("incident")
        && !is_deferred_whole_template(Some(raw), options)
        && !raw
            .as_object()
            .is_some_and(valid_projected_pagerduty_incident)
    {
        return Err(
            "incident must match the bounded authoritative PagerDuty projection".to_owned(),
        );
    }
    Ok(())
}

fn validate_pagerduty_outcome(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    if !options.allow_whole_templates {
        return Ok(());
    }
    if let Some(raw) = input.get("expectedIncidentId")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let v = raw.as_str().unwrap_or("");
        if v.is_empty() || v != v.trim() || v.len() > 300 {
            return Err("expectedIncidentId must be a canonical non-empty identifier".to_owned());
        }
    }
    if let Some(raw) = input.get("expectedSnoozeUntil")
        && !is_deferred_whole_template(Some(raw), options)
        && DateTime::parse_from_rfc3339(raw.as_str().unwrap_or("")).is_err()
    {
        return Err("expectedSnoozeUntil must be RFC3339".to_owned());
    }
    if let Some(raw) = input.get("incident")
        && !is_deferred_whole_template(Some(raw), options)
        && !raw
            .as_object()
            .is_some_and(valid_projected_pagerduty_incident)
    {
        return Err(
            "incident must match the bounded authoritative PagerDuty projection".to_owned(),
        );
    }
    Ok(())
}

/* --------------------- Database Query Tools ------------------------------- */

static DB_SAFE_IDENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("valid db ident"));
static DB_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"--|/\*").expect("valid db comment"));
static DB_DANGEROUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(create|alter|drop|truncate|grant|revoke|copy|listen|notify|vacuum|analyze|call|do|execute|prepare|deallocate|reset|show|begin|commit|rollback|savepoint|release)\b")
        .expect("valid db dangerous")
});
static DB_CTE_WRITE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(insert|update|delete|merge)\b").expect("valid cte"));
static DB_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$(\d+)").expect("valid placeholder"));
static DB_QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"'(?:[^']|'')*'|"(?:[^"]|"")*"|['"]|\$(?:\D|$)"#).expect("valid quoted")
});
static DB_VALUE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^'(create|alter|drop|truncate|grant|revoke|copy|listen|notify|call|do|execute|prepare|deallocate|reset|show|savepoint|release)'$")
        .expect("valid value word")
});
static DB_CODE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bdo[\s\x{0b}]+(?:nothing|update)\b|\b(create|alter|drop|truncate|grant|revoke|copy|listen|notify|vacuum|analyze|call|do|execute|prepare|deallocate|reset|show|begin|commit|rollback|savepoint|release)\b")
        .expect("valid code word")
});
static DB_COLUMN_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:call|release)[\s\x{0b}]*(?:[^\s\x{0b}(]|$)").expect("valid col word")
});
static DB_STEP: LazyLock<Regex> = LazyLock::new(|| {
    let db_name = r#"[\w$"']+(?:[\s\x{0b}]*\.[\s\x{0b}]*[\w$"']+)*"#;
    let pat = r#"(?i)^(?:insert[\s\x{0b}]+into|with(?:[\s\x{0b}]+recursive)?)[\s\x{0b}]+DBNAME|\bon[\s\x{0b}]+conflict[\s\x{0b}]*\([^()']*\)[\s\x{0b}]*do\b|[\w"][\s\x{0b}]*[-+*/%][\s\x{0b}]*\d|(?:\bselect|[.,(])[\s\x{0b}]*\*([^\w\s\x{0b}$.,()'"]?)|(["']{2}[\s\x{0b}]+["']{2}|\)[\s\x{0b}]*\.)|\b\w+[\s\x{0b}]*\([\s\x{0b}]*\*?[\s\x{0b}]*\)|(DBNAME[\s\x{0b}]*\(|[^\w\s\x{0b}$.,()'"]+)"#
        .replace("DBNAME", db_name);
    Regex::new(&pat).expect("valid db step")
});
static DB_KNOWN_STEP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:|[<>]=?|<>|!=|=|(?:all|and|any|as|case|coalesce|else|exists|from|greatest|in|least|not|nullif|on|or|select|then|using|values|when|where)[\s\x{0b}]*\()$")
        .expect("valid known step")
});

fn split_db_sql(sql: &str) -> (String, String, bool) {
    let mut quoted: Vec<String> = Vec::new();
    let mut unclear = sql.contains('\\');
    let mut plain = true;
    let code = DB_QUOTED
        .replace_all(sql, |caps: &regex::Captures<'_>| {
            let part = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            unclear = unclear || part.len() == 1 || part.starts_with('$');
            plain = plain
                && (!part.starts_with('\'')
                    || !DB_DANGEROUS.is_match(part)
                    || DB_VALUE_WORD.is_match(part));
            quoted.push(part.to_owned());
            let first = &part[..1];
            format!(" {first}{first} ")
        })
        .into_owned();
    if unclear {
        return (String::new(), sql.to_owned(), false);
    }
    plain = plain && code.is_ascii();
    for caps in DB_STEP.captures_iter(&code) {
        let g1 = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let g2 = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let g3 = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        plain = plain && g1.is_empty() && g2.is_empty() && DB_KNOWN_STEP.is_match(g3);
    }
    if plain {
        (code, String::new(), true)
    } else {
        (code, quoted.join(" "), false)
    }
}

fn db_refused_word(code: &str, text: &str, plain: bool) -> Option<String> {
    for caps in DB_CODE_WORD.captures_iter(code) {
        let Some(m) = caps.get(1) else {
            continue;
        };
        if plain && m.start() > 0 && DB_COLUMN_WORD.is_match(&code[m.start()..]) {
            continue;
        }
        return Some(m.as_str().to_owned());
    }
    DB_DANGEROUS.find(text).map(|m| m.as_str().to_owned())
}

pub fn validate_db_sql(sql: &str, params_len: usize, kind: &str) -> Result<(), String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("sql is required".to_owned());
    }
    if trimmed.len() > 20_000 {
        return Err("sql is too large".to_owned());
    }
    if trimmed.contains(';') {
        return Err("sql must contain exactly one statement and no semicolon".to_owned());
    }
    let (code, text, plain) = split_db_sql(trimmed);
    let checked = format!("{code} {text}");
    if DB_COMMENT.is_match(&checked) {
        return Err("sql comments are not allowed".to_owned());
    }
    if let Some(word) = db_refused_word(&code, &text, plain) {
        let hint = if code.is_empty() {
            "the statement has a backslash, a $ or an unclosed quote: pass that text in params, or quote the name"
        } else {
            "pass text values in params"
        };
        return Err(format!(
            "sql verb is not allowed: {} ({hint})",
            word.to_uppercase()
        ));
    }
    let verb = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_write = matches!(verb.as_str(), "insert" | "update" | "delete");
    match kind {
        "read" => {
            if verb != "select" && verb != "with" {
                return Err("db.query.read only accepts SELECT statements".to_owned());
            }
            if verb == "with"
                && let Some(m) = DB_CTE_WRITE.find(&checked)
            {
                return Err(format!(
                    "db.query.read only accepts SELECT statements: WITH contains {}",
                    m.as_str().to_uppercase()
                ));
            }
        }
        "write" => {
            if !is_write {
                return Err(
                    "db.query.write only accepts INSERT, UPDATE, or DELETE statements".to_owned(),
                );
            }
        }
        _ => {
            if verb != "select" && !is_write {
                return Err(
                    "transactions accept only SELECT, INSERT, UPDATE, or DELETE statements"
                        .to_owned(),
                );
            }
        }
    }

    let mut seen = HashSet::new();
    let mut max_n = 0usize;
    for caps in DB_PLACEHOLDER.captures_iter(&checked) {
        let n = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<usize>().ok())
            .unwrap_or(0);
        if n == 0 {
            return Err("sql placeholders must start at $1".to_owned());
        }
        seen.insert(n);
        if n > max_n {
            max_n = n;
        }
    }
    for i in 1..=max_n {
        if !seen.contains(&i) {
            return Err("sql placeholders must be contiguous from $1".to_owned());
        }
    }
    if params_len != max_n {
        return Err(format!(
            "params length ({params_len}) must match highest placeholder (${max_n})"
        ));
    }
    Ok(())
}

fn db_placeholder_arity(sql: &str) -> usize {
    let trimmed = sql.trim();
    if trimmed.len() > 20_000 {
        return 0;
    }
    let (code, text, _) = split_db_sql(trimmed);
    let checked = format!("{code} {text}");
    DB_PLACEHOLDER
        .captures_iter(&checked)
        .filter_map(|c| c.get(1)?.as_str().parse::<usize>().ok())
        .max()
        .unwrap_or(0)
}

fn validate_db_identifier(val: &str, field: &str) -> Result<(), String> {
    if val.is_empty() || val != val.trim() || val.len() > 63 || !DB_SAFE_IDENT.is_match(val) {
        return Err(format!(
            "{field} must be a simple Postgres identifier of at most 63 bytes"
        ));
    }
    Ok(())
}

fn validate_db_common(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_trimmed_ident(input, "credential", INTEGRATION_CRED_MAX_RUNES, options)?;
    if let Some(raw) = input.get("timeoutMs")
        && !is_deferred_whole_template(Some(raw), options)
        && bounded_whole_number(raw, 1, 120_000).is_none()
    {
        return Err("timeoutMs must be a whole number from 1 to 120000".to_owned());
    }
    Ok(())
}

fn validate_db_statement(
    sql_raw: &Value,
    params_raw: Option<&Value>,
    kind: &str,
    options: InputValidationOptions,
) -> Result<(), String> {
    let mut params_known = false;
    let mut params_len = 0usize;
    if let Some(pr) = params_raw {
        if !is_deferred_whole_template(Some(pr), options) {
            let Some(arr) = pr.as_array() else {
                return Err("params allows at most 100 JSON values".to_owned());
            };
            if arr.len() > 100 {
                return Err("params allows at most 100 JSON values".to_owned());
            }
            if serde_json::to_vec(pr).map_or(true, |b| b.len() > (256 << 10)) {
                return Err(format!("params exceed the {} byte bound", 256 << 10));
            }
            params_known = true;
            params_len = arr.len();
        }
    } else if options.require_all {
        params_known = true;
    }
    if is_deferred_whole_template(Some(sql_raw), options) {
        return Ok(());
    }
    let Some(sql) = sql_raw.as_str() else {
        return Err("sql must be a string".to_owned());
    };
    if !params_known {
        params_len = db_placeholder_arity(sql);
    }
    validate_db_sql(sql, params_len, kind)
}

fn validate_db_schema(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_db_common(input, options)?;
    if let Some(raw) = input.get("schema")
        && !is_deferred_whole_template(Some(raw), options)
    {
        validate_db_identifier(raw.as_str().unwrap_or(""), "schema")?;
    }
    if let Some(raw) = input.get("tables")
        && !is_deferred_whole_template(Some(raw), options)
    {
        let Some(arr) = raw.as_array() else {
            return Err("tables allows at most 50 names".to_owned());
        };
        if arr.len() > 50 {
            return Err("tables allows at most 50 names".to_owned());
        }
        let mut seen = HashSet::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err("tables entries must be strings".to_owned());
            };
            validate_db_identifier(s, "table")?;
            if !seen.insert(s.to_ascii_lowercase()) {
                return Err("tables entries must be unique case-insensitively".to_owned());
            }
        }
    }
    Ok(())
}

fn validate_db_query(
    input: &Map<String, Value>,
    kind: &str,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_db_common(input, options)?;
    if let Some(raw) = input.get("maxRows")
        && !is_deferred_whole_template(Some(raw), options)
        && bounded_whole_number(raw, 1, 1_000).is_none()
    {
        return Err("maxRows must be a whole number from 1 to 1000".to_owned());
    }
    let Some(sql_raw) = input.get("sql") else {
        return Ok(());
    };
    validate_db_statement(sql_raw, input.get("params"), kind, options)
}

fn validate_db_transaction(
    input: &Map<String, Value>,
    options: InputValidationOptions,
) -> Result<(), String> {
    validate_db_common(input, options)?;
    if let Some(raw) = input.get("maxRowsPerStatement")
        && !is_deferred_whole_template(Some(raw), options)
        && bounded_whole_number(raw, 1, 1_000).is_none()
    {
        return Err("maxRowsPerStatement must be a whole number from 1 to 1000".to_owned());
    }
    let Some(raw) = input.get("statements") else {
        return Ok(());
    };
    if is_deferred_whole_template(Some(raw), options) {
        return Ok(());
    }
    let Some(stmts) = raw.as_array() else {
        return Err("statements must list 1..10 entries".to_owned());
    };
    if stmts.is_empty() || stmts.len() > 10 {
        return Err("statements must list 1..10 entries".to_owned());
    }
    if serde_json::to_vec(raw).map_or(true, |b| b.len() > (512 << 10)) {
        return Err(format!("statements exceed the {} byte bound", 512 << 10));
    }
    for (idx, raw_stmt) in stmts.iter().enumerate() {
        let Some(stmt) = raw_stmt.as_object() else {
            return Err(format!("statements[{idx}] must be an object"));
        };
        for field in stmt.keys() {
            if field != "sql" && field != "params" {
                return Err(format!("statements[{idx}].{field} is not supported"));
            }
        }
        let Some(sql_raw) = stmt.get("sql") else {
            return Err(format!("statements[{idx}].sql is required"));
        };
        validate_db_statement(sql_raw, stmt.get("params"), "any", options)
            .map_err(|e| format!("statements[{idx}]: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn database_sql_is_one_plain_statement() {
        for (kind, sql) in [
            ("read", "select $$a$$"),
            ("read", "with x as (select 1 as v) select v from x"),
            (
                "read",
                "select id from t where note = 'release' order by release",
            ),
            (
                "write",
                "insert into t (id) values (1) on conflict do nothing",
            ),
            ("any", "delete from t"),
        ] {
            assert_eq!(validate_db_sql(sql, 0, kind), Ok(()), "{sql}");
        }
        for (kind, sql, problem) in [
            ("read", "select 1; drop table t", "no semicolon"),
            ("read", "select 1 -- x", "comments are not allowed"),
            ("read", "select dblink_exec('c', 'drop table t')", "DROP"),
            (
                "read",
                "with x as (delete from t returning id) select id from x",
                "DELETE",
            ),
            (
                "write",
                "with x as (select 1) insert into t select 1",
                "only accepts INSERT",
            ),
            (
                "write",
                "insert into t values ('drop' || ' table t')",
                "DROP",
            ),
            ("any", "vacuum full", "VACUUM"),
            ("read", "select $1", "params length"),
        ] {
            let refusal = validate_db_sql(sql, 0, kind).unwrap_err();
            assert!(refusal.contains(problem), "{sql}: {refusal}");
        }
        let call = |statement: Value| {
            let input = json!({ "credential": "db", "statements": [statement] });
            validate_tool_input_strict("db.query.transaction", input.as_object().unwrap())
        };
        assert_eq!(
            call(json!({ "sql": "delete from t where id = $1", "params": [1] })),
            Ok(())
        );
        assert!(call(json!({ "sql": "drop table t" })).is_err());
    }

    #[test]
    fn validates_builtin_tools_strict_and_partial() {
        let empty = Map::new();
        assert!(validate_tool_input_strict("invented.call", &empty).is_err());
        assert!(validate_tool_input_strict("text.uppercase", &empty).is_err());
        assert!(validate_tool_input_partial("text.uppercase", &empty).is_ok());

        let bad_type = json!({"value": 42}).as_object().unwrap().clone();
        assert!(validate_tool_input_partial("text.uppercase", &bad_type).is_err());

        let ok_http = json!({"url": "https://example.com"})
            .as_object()
            .unwrap()
            .clone();
        assert!(validate_tool_input_strict("http.request", &ok_http).is_ok());

        let bad_http = json!({"url": "https://example.com", "maxRedirects": 21})
            .as_object()
            .unwrap()
            .clone();
        assert!(validate_tool_input_strict("http.request", &bad_http).is_err());

        let templated_pick = json!({"path": "id", "source": "{{context.load.output.payload}}"})
            .as_object()
            .unwrap()
            .clone();
        assert!(validate_tool_input_strict("json.pick", &templated_pick).is_ok());
    }

    #[test]
    fn rejects_public_suffix_wildcards_in_http_auth() {
        let bad = json!({
            "url": "https://api.example.com",
            "auth": { "type": "bearer", "credential": "tok", "allowedHosts": ["*.com"] }
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(resolve_http_node_config(&bad, true).is_err());

        let ok = json!({
            "url": "https://api.example.com",
            "auth": { "type": "bearer", "credential": "tok", "allowedHosts": ["*.example.com"] }
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(resolve_http_node_config(&ok, true).is_ok());
    }

    #[test]
    fn enforces_slack_post_webhook_send_and_pagerduty_incident_id_validation() {
        let bad_webhook_url = json!({
            "credential": "partner-webhook",
            "url": "ftp://example.com/hook",
            "payload": { "event": "x" }
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("webhook.send", &bad_webhook_url).is_err());

        let bad_webhook_sig = json!({
            "credential": "partner-webhook",
            "url": "https://example.com/hook",
            "payload": { "event": "x" },
            "signatureHeader": "Authorization"
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("webhook.send", &bad_webhook_sig).is_err());

        let ok_webhook = json!({
            "credential": "partner-webhook",
            "url": "https://example.com/hook",
            "payload": { "event": "x" }
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("webhook.send", &ok_webhook).is_ok());

        let ok_slack_blocks = json!({
            "credential": "incidents-slack",
            "text": "hello",
            "blocks": [{ "type": "section", "text": { "type": "plain_text", "text": "hi" } }]
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("slack.post", &ok_slack_blocks).is_ok());

        let bad_slack = json!({
            "credential": "incidents-slack",
            "text": "   "
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("slack.post", &bad_slack).is_err());

        let bad_pd = json!({
            "credential": "pd_token",
            "requesterEmail": "oncall@example.com",
            "incidentId": "../users/me"
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("pagerduty.incident.get", &bad_pd).is_err());

        let ok_pd = json!({
            "credential": "pd_token",
            "requesterEmail": "oncall@example.com",
            "incidentId": "Q1234ABC"
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(validate_tool_input_strict("pagerduty.incident.get", &ok_pd).is_ok());
    }
}
