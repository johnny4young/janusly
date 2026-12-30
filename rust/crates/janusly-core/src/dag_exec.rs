use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::grammar::{
    CatalogAnswers, Scope, TemplateCall, eval_template_call, evaluate_expression, get_by_path,
    is_template_call,
};
use crate::runmap::parse_absolute_instant;
use crate::signature::{is_network_failure, is_timeout_failure};
use crate::workflow::{Node, Workflow};
use crate::workflow_validate::{
    parse_input_schema_value, parse_iso_duration_millis, validate_input_value,
    validate_wait_until_config,
};

pub const RETRY_MAX_DELAY_MS: f64 = 3_600_000.0;
pub const LOOP_SUPERSEDED_CODE: &str = "LOOP_EXECUTION_SUPERSEDED";
pub const JSON_TOOL_MAX_BYTES: usize = 2 << 20;
pub const JSON_TOOL_MAX_DEPTH: usize = 64;
pub const JSON_PATH_MAX_BYTES: usize = 1_024;
pub const JSON_PATH_MAX_PARTS: usize = 64;
pub const CSV_BUFFERED_MAX_BYTES: usize = 2 << 20;
pub const CSV_MAX_ROWS: usize = 10_000;
pub const CSV_MAX_COLUMNS: usize = 500;
pub const CSV_MAX_CELL_BYTES: usize = 256 << 10;

static HTTP_STATUS_FAMILY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d)xx$").expect("valid status regex"));
static TEMPLATE_SPAN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([^{}]+)\}\}").expect("valid template regex"));
static PERSISTENCE_ONLY_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\{\{\s*(?:secret|env)\.[^}]+\s*\}\}").expect("valid mask re")
});

/* --------------------- DAG Readiness & On-Error Routing ------------------ */

pub fn is_open_node_status(status: &str) -> bool {
    matches!(status, "pending" | "queued" | "running" | "waiting")
}

pub fn deps_satisfied(wf: &Workflow, node_id: &str, statuses: &HashMap<String, String>) -> bool {
    for edge in &wf.edges {
        if edge.to != node_id {
            continue;
        }
        let from = statuses.get(&edge.from).map(String::as_str).unwrap_or("");
        if edge.on_error {
            if from != "failed" {
                return false;
            }
        } else if !matches!(from, "succeeded" | "skipped") {
            return false;
        }
    }
    true
}

pub fn deps_doomed(wf: &Workflow, node_id: &str, statuses: &HashMap<String, String>) -> bool {
    for edge in &wf.edges {
        if edge.to != node_id {
            continue;
        }
        let from = statuses.get(&edge.from).map(String::as_str).unwrap_or("");
        if edge.on_error {
            if matches!(from, "succeeded" | "skipped") {
                return true;
            }
        } else if from == "failed" {
            return true;
        }
    }
    false
}

pub fn node_failure_handled(wf: &Workflow, node_id: &str) -> bool {
    wf.edges.iter().any(|e| e.on_error && e.from == node_id)
}

/* --------------------- Structured Errors & Retry Policy ------------------ */

#[derive(Debug, Clone)]
pub struct ExecError {
    pub message: String,
    pub name: String,
    pub code: String,
    pub status_code: i32,
    pub details: Option<Value>,
    pub write_side: bool,
}

impl ExecError {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            name: "Error".to_owned(),
            code: String::new(),
            status_code: 0,
            details: None,
            write_side: false,
        }
    }

    pub fn coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            name: "Error".to_owned(),
            code: code.into(),
            status_code: 0,
            details: None,
            write_side: false,
        }
    }

    pub fn http_status(status: u16, message: impl Into<String>, details: Option<Value>) -> Self {
        Self {
            message: message.into(),
            name: "HttpError".to_owned(),
            code: format!("HTTP_{status}"),
            status_code: status as i32,
            details,
            write_side: false,
        }
    }

    pub fn to_serialized_map(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("message".to_owned(), json!(self.message));
        out.insert(
            "name".to_owned(),
            json!(if self.name.is_empty() {
                "Error"
            } else {
                &self.name
            }),
        );
        if !self.code.is_empty() {
            out.insert("code".to_owned(), json!(self.code));
        }
        if self.status_code != 0 {
            out.insert("statusCode".to_owned(), json!(self.status_code));
        }
        if let Some(ref details) = self.details {
            out.insert("details".to_owned(), details.clone());
        }
        if self.write_side {
            out.insert("writeSide".to_owned(), json!(true));
        }
        out
    }
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExecError {}

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: i32,
    pub delay_ms: f64,
    pub backoff: String,
    pub max_delay_ms: Option<f64>,
    pub jitter: bool,
    pub retry_on: Vec<String>,
    pub ignore_on: Vec<String>,
}

pub fn parse_retry_policy(config: &Map<String, Value>) -> Option<RetryPolicy> {
    let raw = config.get("retry")?.as_object()?;
    let max_attempts = raw
        .get("maxAttempts")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .clamp(1, 10) as i32;
    let delay_ms = raw
        .get("delayMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(1000.0)
        .min(RETRY_MAX_DELAY_MS);
    let backoff = raw
        .get("backoff")
        .and_then(Value::as_str)
        .filter(|b| matches!(*b, "fixed" | "exponential"))
        .unwrap_or("exponential")
        .to_owned();
    let max_delay_ms = raw
        .get("maxDelayMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0);
    let jitter = raw.get("jitter").and_then(Value::as_bool).unwrap_or(false);
    let str_vec = |key: &str| -> Vec<String> {
        raw.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(RetryPolicy {
        max_attempts,
        delay_ms,
        backoff,
        max_delay_ms,
        jitter,
        retry_on: str_vec("retryOn"),
        ignore_on: str_vec("ignoreOn"),
    })
}

pub fn classify_error(serr: &Map<String, Value>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut labels = Vec::new();
    let mut add = |label: String| {
        if !label.is_empty() && seen.insert(label.clone()) {
            labels.push(label);
        }
    };
    let name = serr.get("name").and_then(Value::as_str).unwrap_or("");
    let code = serr.get("code").and_then(Value::as_str).unwrap_or("");
    add(name.to_owned());
    add(code.to_owned());
    let status = serr.get("statusCode").and_then(Value::as_i64).unwrap_or(0);
    if status != 0 {
        add(status.to_string());
        add(format!("{}xx", status / 100));
    }
    let message = serr.get("message").and_then(Value::as_str).unwrap_or("");
    let lower = message.to_ascii_lowercase();
    if lower.contains("timeout")
        || lower.contains("timed out")
        || is_timeout_failure(message)
        || is_timeout_failure(code)
        || code == "NODE_TIMEOUT"
    {
        add("timeout".to_owned());
    }
    let message_network = status == 0 && (lower.contains("network") || is_network_failure(message));
    if message_network || is_network_failure(code) {
        add("network".to_owned());
    }
    labels
}

fn matches_pattern(label: &str, pattern: &str) -> bool {
    if label == pattern {
        return true;
    }
    if let Some(caps) = HTTP_STATUS_FAMILY_RE.captures(pattern) {
        let prefix = &caps[1];
        return label.len() == 3 && label.starts_with(prefix);
    }
    false
}

pub fn should_retry(serr: &Map<String, Value>, policy: Option<&RetryPolicy>) -> bool {
    let Some(policy) = policy else {
        return false;
    };
    let code = serr.get("code").and_then(Value::as_str).unwrap_or("");
    let name = serr.get("name").and_then(Value::as_str).unwrap_or("");
    let write_side = serr
        .get("writeSide")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if write_side
        || name == "ToolApprovalError"
        || matches!(
            code,
            "LOOP_INPUTS_CHANGED" | "LOOP_AMBIGUOUS_ITEMS" | LOOP_SUPERSEDED_CODE
        )
    {
        return false;
    }
    let labels = classify_error(serr);
    let matches_any = |patterns: &[String]| {
        patterns
            .iter()
            .any(|p| labels.iter().any(|l| matches_pattern(l, p)))
    };
    if matches_any(&policy.ignore_on) {
        return false;
    }
    if policy.retry_on.is_empty() {
        return true;
    }
    matches_any(&policy.retry_on)
}

pub fn compute_retry_delay_ms(attempt: i32, policy: &RetryPolicy, rand_unit: f64) -> f64 {
    let raw = if policy.backoff == "exponential" {
        policy.delay_ms * 2_f64.powi((attempt - 1).max(0))
    } else {
        policy.delay_ms
    };
    let mut capped = raw;
    if let Some(max_d) = policy.max_delay_ms {
        capped = capped.min(max_d);
    }
    capped = capped.min(RETRY_MAX_DELAY_MS);
    if !policy.jitter {
        return capped;
    }
    let min_val = (capped * 0.5).floor();
    (min_val + rand_unit.clamp(0.0, 1.0) * (capped - min_val)).floor()
}

pub fn retry_delay_ms(
    serr: &Map<String, Value>,
    attempt: i32,
    policy: &RetryPolicy,
    rand_unit: f64,
) -> f64 {
    let delay = compute_retry_delay_ms(attempt, policy, rand_unit);
    if serr.get("code").and_then(Value::as_str) != Some("HTTP_AUTH_RATE_LIMITED") {
        return delay;
    }
    let seconds = serr
        .get("details")
        .and_then(Value::as_object)
        .and_then(|d| d.get("retryAfterSec"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    delay.max(seconds * 1000.0).min(RETRY_MAX_DELAY_MS)
}

/* --------------------- Template Rendering & Redaction -------------------- */

pub struct RenderOutput {
    pub rendered: Value,
    pub unresolved_paths: Vec<String>,
    pub redacted_values: Vec<String>,
    /// Where each `{{...}}` that a later pass must resolve starts.
    pub deferred_spans: HashSet<String>,
}

pub fn template_spans(expression: &str) -> Vec<String> {
    TEMPLATE_SPAN_RE
        .find_iter(expression)
        .map(|m| m.as_str().to_owned())
        .collect()
}

const TEMPLATED_EXPRESSION_CATALOG: &str =
    "catalog() cannot run in a condition that contains {{...}}; pass the path directly";

/// The expressions in a node's config, evaluated as authored. A render sees
/// only their `{{...}}` spans, so run data is never parsed as syntax.
#[derive(Default)]
pub struct AuthoredExpressions {
    bare_templates: bool,
    /// By JSON pointer: the authored text and the rendered spans.
    entries: HashMap<String, (String, Vec<Value>)>,
}

impl AuthoredExpressions {
    pub fn hold(node_type: &str, config: &mut Value) -> Self {
        let pointers = match node_type {
            "condition" => vec!["/expression".to_owned()],
            "loop" if config["mode"] == "filter" => {
                vec!["/expression".to_owned(), "/condition".to_owned()]
            }
            "router" | "router_llm" => (0..config["candidates"].as_array().map_or(0, Vec::len))
                .map(candidate_condition_pointer)
                .collect(),
            _ => Vec::new(),
        };
        let mut entries = HashMap::new();
        for pointer in pointers {
            if let Some(slot) = config.pointer_mut(&pointer)
                && let Some(text) = slot.as_str().map(str::to_owned)
            {
                *slot = Value::from(template_spans(&text));
                entries.insert(pointer, (text, Vec::new()));
            }
        }
        Self {
            bare_templates: node_type != "condition",
            entries,
        }
    }

    /// Takes the rendered spans and puts the authored text back.
    pub fn restore(&mut self, config: &mut Value) {
        for (pointer, (text, values)) in &mut self.entries {
            if let Some(slot) = config.pointer_mut(pointer) {
                let rendered = std::mem::replace(slot, Value::String(text.clone()));
                if let Value::Array(rendered) = rendered {
                    *values = rendered;
                }
            }
        }
    }

    pub fn text(&self, pointer: &str) -> Option<&str> {
        self.entries.get(pointer).map(|(text, _)| text.as_str())
    }

    pub fn evaluate<'a>(&'a self, pointer: &str, scope: Scope<'a>) -> Result<bool, String> {
        let Some((text, values)) = self.entries.get(pointer) else {
            return Err("expression is not in the workflow definition".to_owned());
        };
        evaluate_expression(
            text,
            &Scope {
                template_values: Some(values),
                bare_templates: self.bare_templates,
                catalog_refused: text
                    .contains("{{")
                    .then(|| TEMPLATED_EXPRESSION_CATALOG.to_owned()),
                ..scope
            },
        )
    }
}

fn candidate_condition_pointer(index: usize) -> String {
    format!("/candidates/{index}/condition")
}

pub fn mask_persistence_only_refs(template: &str) -> String {
    PERSISTENCE_ONLY_REF_RE
        .replace_all(template, "[redacted]")
        .into_owned()
}

/// Values shorter than this could not be masked without mangling the output.
pub const MIN_REDACTED_LENGTH: usize = 4;
pub const MAX_RECORDED_UNRESOLVED_PATHS: usize = 20;

/// A longer chain of `{{inputs.*}}` references reads as unresolved, and so does
/// one that comes back to itself.
const MAX_AUTHORED_INPUT_DEPTH: usize = 4;
const MAX_AUTHORED_INPUT_READS: usize = 10_000;

type SecretLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Default)]
pub struct RenderOptions<'a> {
    /// Roots left verbatim for a later pass.
    pub deferred_roots: &'a [&'a str],
    /// Get UPPERCASED names. A secret that is not found fails the render; an
    /// unset variable renders empty.
    pub lookup_secret: Option<SecretLookup<'a>>,
    pub lookup_env: Option<SecretLookup<'a>>,
    pub catalog: Option<&'a CatalogAnswers>,
    pub second_pass: Option<SecondPass<'a>>,
    /// `inputs` is this config as authored, so what a reference to it returns is
    /// rendered too. For nodes whose config a later pass reads again.
    pub authored_inputs: bool,
}

/// A render over an already rendered value. Only what the first pass deferred
/// resolves there: any other `{{...}}` came from run data and stays text, except
/// that a call reads as unresolved.
pub struct SecondPass<'a> {
    pub deferred_spans: &'a HashSet<String>,
    /// Where the value sits in the config that the first pass rendered.
    pub path: String,
}

struct RenderState<'a> {
    opts: &'a RenderOptions<'a>,
    unresolved: BTreeSet<String>,
    redacted: Vec<String>,
    deferred_spans: HashSet<String>,
    /// The `inputs.*` references being followed, outermost first.
    authored_inputs: Vec<String>,
    authored_reads: usize,
}

pub fn render_template_with_redactions(
    value: &Value,
    scope: &Value,
    opts: &RenderOptions<'_>,
) -> Result<RenderOutput, String> {
    let mut state = RenderState {
        opts,
        unresolved: BTreeSet::new(),
        redacted: Vec::new(),
        deferred_spans: HashSet::new(),
        authored_inputs: Vec::new(),
        authored_reads: 0,
    };
    let path = opts.second_pass.as_ref().map_or("", |pass| &pass.path);
    let rendered = state.value(value, path, 0, scope)?;
    Ok(RenderOutput {
        rendered,
        unresolved_paths: state.unresolved.into_iter().collect(),
        redacted_values: state.redacted,
        deferred_spans: state.deferred_spans,
    })
}

impl RenderState<'_> {
    /// `base` is where a string starts inside the rendered one at `path`.
    fn value(
        &mut self,
        value: &Value,
        path: &str,
        base: usize,
        scope: &Value,
    ) -> Result<Value, String> {
        match value {
            Value::String(text) => self.string(text, path, base, scope),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, item)| self.value(item, &format!("{path}/{index}"), 0, scope))
                .collect(),
            Value::Object(map) => {
                let mut out = Map::with_capacity(map.len());
                for (key, item) in map {
                    let rendered = self.value(item, &format!("{path}/{key:?}"), 0, scope)?;
                    out.insert(key.clone(), rendered);
                }
                Ok(Value::Object(out))
            }
            other => Ok(other.clone()),
        }
    }

    /// `None` keeps the span as it is. It is located by where it starts:
    /// `read_at` in this string, `write_at` in the rendered one. A value that
    /// replaces it starts at `value_at`.
    fn span(
        &mut self,
        expr: &str,
        path: &str,
        (read_at, write_at, value_at): (usize, usize, usize),
        scope: &Value,
    ) -> Result<Option<Value>, String> {
        let opts = self.opts;
        let is_call = is_template_call(expr);
        if let Some(pass) = &opts.second_pass
            && !pass.deferred_spans.contains(&format!("{path}@{read_at}"))
        {
            if !is_call {
                return Ok(None);
            }
            self.track_unresolved(expr);
            return Ok(Some(Value::Null));
        }
        if is_call {
            return match eval_template_call(expr, scope, opts.deferred_roots, opts.catalog)? {
                TemplateCall::Deferred => {
                    self.deferred_spans.insert(format!("{path}@{write_at}"));
                    Ok(None)
                }
                TemplateCall::Unresolved => {
                    self.track_unresolved(expr);
                    Ok(Some(Value::Null))
                }
                TemplateCall::Value(value) => Ok(Some(value)),
            };
        }
        if is_deferred_path(expr, opts.deferred_roots) {
            self.deferred_spans.insert(format!("{path}@{write_at}"));
            return Ok(None);
        }
        if let Some(name) = expr.strip_prefix("secret.") {
            let name = name.to_uppercase();
            let value = opts
                .lookup_secret
                .and_then(|lookup| lookup(&name))
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("Missing secret: {name}"))?;
            self.track_redacted(&value);
            return Ok(Some(Value::String(value)));
        }
        if let Some(name) = expr.strip_prefix("env.") {
            let value = opts
                .lookup_env
                .and_then(|lookup| lookup(&name.to_uppercase()));
            let Some(value) = value else {
                self.track_unresolved(expr);
                return Ok(Some(Value::Null));
            };
            self.track_redacted(&value);
            return Ok(Some(Value::String(value)));
        }
        let found = get_by_path(scope, expr);
        if found.is_none() {
            self.track_unresolved(expr);
        }
        if let Some(authored) = found
            && opts.authored_inputs
            && expr.starts_with("inputs.")
        {
            self.authored_reads += 1;
            if self.authored_inputs.len() >= MAX_AUTHORED_INPUT_DEPTH
                || self.authored_reads > MAX_AUTHORED_INPUT_READS
                || self.authored_inputs.iter().any(|open| open == expr)
            {
                self.track_unresolved(expr);
                return Ok(Some(Value::Null));
            }
            self.authored_inputs.push(expr.to_owned());
            let rendered = self.value(authored, path, value_at, scope);
            self.authored_inputs.pop();
            return rendered.map(Some);
        }
        Ok(Some(found.cloned().unwrap_or_default()))
    }

    fn string(
        &mut self,
        text: &str,
        path: &str,
        base: usize,
        scope: &Value,
    ) -> Result<Value, String> {
        if !text.contains("{{") {
            return Ok(Value::String(text.to_owned()));
        }
        // A string that is one reference keeps the native type of its value.
        if let Some(inner) = text
            .trim()
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            && !inner.contains("{{")
            && !inner.contains("}}")
        {
            let at = text.find("{{").unwrap_or(0);
            return Ok(
                match self.span(inner.trim(), path, (at, base + at, base), scope)? {
                    None => Value::String(text.to_owned()),
                    Some(Value::Null) => Value::String(String::new()),
                    Some(value) => value,
                },
            );
        }
        let mut result = String::with_capacity(text.len());
        let mut last = 0usize;
        for caps in TEMPLATE_SPAN_RE.captures_iter(text) {
            let Some(whole) = caps.get(0) else { continue };
            result.push_str(&text[last..whole.start()]);
            let write_at = base + result.len();
            let at = (whole.start(), write_at, write_at);
            match self.span(caps[1].trim(), path, at, scope)? {
                None => result.push_str(whole.as_str()),
                Some(Value::Null) => {}
                Some(Value::String(s)) => result.push_str(&s),
                Some(other) => result.push_str(&other.to_string()),
            }
            last = whole.end();
        }
        result.push_str(&text[last..]);
        Ok(Value::String(result))
    }

    fn track_redacted(&mut self, value: &str) {
        if value.len() >= MIN_REDACTED_LENGTH && !self.redacted.iter().any(|known| known == value) {
            self.redacted.push(value.to_owned());
        }
    }

    /// Names of variables stay out of the evidence.
    fn track_unresolved(&mut self, expr: &str) {
        let safe = if expr.starts_with("env.") {
            "env.*".to_owned()
        } else {
            expr.chars().take(160).collect()
        };
        self.unresolved.insert(safe);
    }
}

fn is_deferred_path(expr: &str, deferred_roots: &[&str]) -> bool {
    let root = expr.split('.').next().unwrap_or("");
    deferred_roots.contains(&root)
}

pub fn redact_values(value: &Value, secrets: &[String]) -> Value {
    redact_strings(value, &known_secrets(secrets))
}

fn known_secrets(secrets: &[String]) -> Vec<&str> {
    let known = secrets.iter().map(String::as_str);
    known.filter(|secret| !secret.is_empty()).collect()
}

/// Masks every stretch of `text` that a secret covers. Secrets that overlap
/// share one mask, so none leaves its rest behind.
///
/// `cut_off` says that more text followed: an end that begins a secret is
/// masked too, from `MIN_REDACTED_LENGTH` bytes on.
fn redact_ranges(text: &str, secrets: &[&str], cut_off: bool) -> String {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for secret in secrets {
        let step = secret.chars().next().map_or(1, char::len_utf8);
        let mut from = 0;
        while let Some(found) = text[from..].find(secret) {
            let start = from + found;
            ranges.push((start, start + secret.len()));
            from = start + step;
        }
        if cut_off {
            // A cut inside a character decodes as one replacement character.
            let whole = text.strip_suffix('\u{FFFD}').unwrap_or(text);
            let begins =
                |size: &usize| secret.is_char_boundary(*size) && whole.ends_with(&secret[..*size]);
            let longest = whole.len().min(secret.len() - 1);
            if let Some(size) = (MIN_REDACTED_LENGTH..=longest).rev().find(begins) {
                ranges.push((whole.len() - size, text.len()));
            }
        }
    }
    ranges.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut shown = 0;
    let mut ranges = ranges.into_iter().peekable();
    while let Some((start, mut end)) = ranges.next() {
        while let Some((_, next_end)) = ranges.next_if(|(next, _)| *next < end) {
            end = end.max(next_end);
        }
        out.push_str(&text[shown..start]);
        out.push_str("[redacted]");
        shown = end;
    }
    out.push_str(&text[shown..]);
    out
}

#[derive(Debug, Clone, Copy)]
pub enum TextLimit {
    Bytes(usize),
    Chars(usize),
}

/// The one way to shorten text from outside: masks the secrets first, because
/// the part of one that a cut leaves behind can no longer be recognized.
/// `scrub` runs in between, for secrets known only by their shape. The flag
/// says whether anything was cut.
pub fn redact_then_cut(
    text: &str,
    secrets: &[String],
    cut_off: bool,
    scrub: impl Fn(&str) -> String,
    limit: TextLimit,
) -> (String, bool) {
    let mut safe = scrub(&redact_ranges(text, &known_secrets(secrets), cut_off));
    let end = match limit {
        TextLimit::Bytes(max) if safe.len() > max => safe.floor_char_boundary(max),
        TextLimit::Bytes(_) => safe.len(),
        TextLimit::Chars(max) => {
            let next = safe.char_indices().nth(max);
            next.map_or(safe.len(), |(at, _)| at)
        }
    };
    let cut = end < safe.len();
    safe.truncate(end);
    (safe, cut)
}

fn redact_strings(value: &Value, secrets: &[&str]) -> Value {
    if secrets.is_empty() {
        return value.clone();
    }
    match value {
        Value::String(s) => Value::String(redact_ranges(s, secrets, false)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| redact_strings(v, secrets)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_strings(v, secrets)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/* --------------------- Fork / Join / Router / Waiting -------------------- */

pub fn resolve_parallel_fork_branches(
    config: &Map<String, Value>,
) -> Result<Vec<Value>, ExecError> {
    let Some(arr) = config.get("branches").and_then(Value::as_array) else {
        return Err(ExecError::plain(
            "parallel_fork requires config.branches with at least 2 entries",
        ));
    };
    if arr.len() < 2 {
        return Err(ExecError::plain(
            "parallel_fork requires config.branches with at least 2 entries",
        ));
    }
    Ok(arr.clone())
}

pub fn resolve_join_sources(
    config: &Map<String, Value>,
) -> Result<BTreeMap<String, String>, ExecError> {
    let Some(obj) = config.get("sources").and_then(Value::as_object) else {
        return Err(ExecError::plain("join requires config.sources object"));
    };
    let mut sources = BTreeMap::new();
    for (label, pred) in obj {
        let Some(pred_id) = pred.as_str().filter(|s| !s.trim().is_empty()) else {
            return Err(ExecError::plain(format!(
                "join source {label:?} must be a non-empty node id"
            )));
        };
        sources.insert(label.clone(), pred_id.to_owned());
    }
    if sources.is_empty() {
        return Err(ExecError::plain("join requires at least one source"));
    }
    Ok(sources)
}

#[derive(Debug, Clone)]
pub struct WaitingSignal {
    pub reason: String,
    pub metadata: Map<String, Value>,
    pub wake_at: Option<DateTime<Utc>>,
}

pub fn execute_wait_until_config(
    config: &Map<String, Value>,
    now: DateTime<Utc>,
) -> Result<WaitingSignal, ExecError> {
    if let Err((code, msg)) = validate_wait_until_config(config) {
        return Err(ExecError::coded(code, msg));
    }
    let (delay_ms, wake_at, source) =
        if let Some(dur) = config.get("duration").and_then(Value::as_str) {
            let ms = parse_iso_duration_millis(dur).ok_or_else(|| {
                ExecError::coded("wait_until_invalid_duration", "Invalid ISO duration")
            })?;
            let wake = now + ChronoDuration::milliseconds(ms.round() as i64);
            (ms, wake, "duration")
        } else {
            let until = config.get("until").and_then(Value::as_str).unwrap_or("");
            let instant = parse_absolute_instant(until).ok_or_else(|| {
                ExecError::coded("wait_until_invalid_until", "Invalid absolute instant")
            })?;
            let diff = (instant - now).num_milliseconds().max(0) as f64;
            (diff, instant, "until")
        };
    let mut metadata = Map::new();
    metadata.insert("kind".to_owned(), json!("timer"));
    metadata.insert("wakeAt".to_owned(), json!(format_millis_z(wake_at)));
    metadata.insert("durationMs".to_owned(), json!(delay_ms));
    metadata.insert("source".to_owned(), json!(source));
    Ok(WaitingSignal {
        reason: "Waiting for scheduled time".to_owned(),
        metadata,
        wake_at: Some(wake_at),
    })
}

pub fn execute_approval_config(
    run_id: &str,
    node_id: &str,
    config: &Map<String, Value>,
    now: DateTime<Utc>,
) -> Result<WaitingSignal, ExecError> {
    let mut metadata = Map::new();
    metadata.insert("kind".to_owned(), json!("approval"));
    metadata.insert(
        "resumeToken".to_owned(),
        json!(format!("{run_id}:{node_id}")),
    );
    if let Some(title) = trimmed_str(config.get("title")) {
        metadata.insert("title".to_owned(), json!(title));
    } else if let Some(msg) = trimmed_str(config.get("message")) {
        metadata.insert("title".to_owned(), json!(msg));
    }
    if let Some(desc) = trimmed_str(config.get("description")) {
        metadata.insert("description".to_owned(), json!(desc));
    }
    if let Some(assignee) = trimmed_str(config.get("assignee")) {
        metadata.insert("assignee".to_owned(), json!(assignee));
    }
    let on_timeout = trimmed_str(config.get("onTimeout")).unwrap_or("fail");
    let mut wake_at = None;
    if let Some(ms) = config.get("decisionTimeoutMs").and_then(Value::as_f64)
        && ms.is_finite()
        && ms > 0.0
    {
        metadata.insert("decisionTimeoutMs".to_owned(), json!(ms));
        metadata.insert("onTimeout".to_owned(), json!(on_timeout));
    } else if let Some(dur) = trimmed_str(config.get("timeout"))
        && let Some(ms) = parse_iso_duration_millis(dur)
    {
        metadata.insert("decisionTimeoutMs".to_owned(), json!(ms));
        metadata.insert("onTimeout".to_owned(), json!(on_timeout));
    } else if let Some(until) = trimmed_str(config.get("deadlineAt"))
        && let Some(inst) = parse_absolute_instant(until)
    {
        let delay = (inst - now).num_milliseconds().max(0) as f64;
        metadata.insert("deadlineAt".to_owned(), json!(format_millis_z(inst)));
        metadata.insert("delayMs".to_owned(), json!(delay));
        metadata.insert("onTimeout".to_owned(), json!(on_timeout));
        wake_at = Some(inst);
    }
    if let Some(esc) = trimmed_str(config.get("escalateTo")) {
        metadata.insert("escalateTo".to_owned(), json!(esc));
    }
    if let Some(nudge) = trimmed_str(config.get("nudgeEvery"))
        && let Some(ms) = parse_iso_duration_millis(nudge)
    {
        metadata.insert("nudgeEveryMs".to_owned(), json!(ms));
        let max_nudges = config
            .get("maxNudges")
            .and_then(Value::as_i64)
            .unwrap_or(3)
            .clamp(1, 20);
        metadata.insert("maxNudges".to_owned(), json!(max_nudges));
    }
    Ok(WaitingSignal {
        reason: "Waiting for human approval".to_owned(),
        metadata,
        wake_at,
    })
}

pub fn materialize_approval_waiting_metadata(
    metadata: &mut Map<String, Value>,
    checkpoint_at: DateTime<Utc>,
) {
    if metadata.get("kind").and_then(Value::as_str) != Some("approval") {
        return;
    }
    if let Some(timeout_ms) = metadata.get("decisionTimeoutMs").and_then(Value::as_f64)
        && timeout_ms > 0.0
        && !metadata.contains_key("deadlineAt")
    {
        let deadline = checkpoint_at + ChronoDuration::milliseconds(timeout_ms.round() as i64);
        metadata.insert("deadlineAt".to_owned(), json!(format_millis_z(deadline)));
        metadata.insert("delayMs".to_owned(), json!(timeout_ms));
    }
    if let Some(nudge_ms) = metadata.get("nudgeEveryMs").and_then(Value::as_f64)
        && nudge_ms > 0.0
        && !metadata.contains_key("nextNudgeAt")
    {
        let next = checkpoint_at + ChronoDuration::milliseconds(nudge_ms.round() as i64);
        metadata.insert("nextNudgeAt".to_owned(), json!(format_millis_z(next)));
        metadata.insert("nudgesSent".to_owned(), json!(0));
    }
}

pub fn execute_human_form_config(config: &Map<String, Value>) -> Result<WaitingSignal, ExecError> {
    let Some(schema_val) = config.get("schema") else {
        return Err(ExecError::coded(
            "human_form_schema_required",
            "human_form requires config.schema with at least one property",
        ));
    };
    let Some(schema_obj) = schema_val.as_object() else {
        return Err(ExecError::coded(
            "human_form_schema_required",
            "human_form requires config.schema with at least one property",
        ));
    };
    let props = schema_obj
        .get("properties")
        .and_then(Value::as_object)
        .filter(|p| !p.is_empty());
    let Some(props) = props else {
        return Err(ExecError::coded(
            "human_form_schema_required",
            "human_form requires config.schema with at least one property",
        ));
    };
    let Some(input_schema) = parse_input_schema_value(Some(schema_val)) else {
        return Err(ExecError::coded(
            "human_form_schema_required",
            "human_form requires config.schema with at least one property",
        ));
    };
    if let Some(st) = schema_obj.get("type").and_then(Value::as_str)
        && st != "object"
    {
        return Err(ExecError::coded(
            "human_form_schema_required",
            "human_form schema must be an object schema",
        ));
    }
    let required_set: HashSet<&str> = schema_obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut names: Vec<&str> = props.keys().map(String::as_str).collect();
    names.sort_unstable();
    let fields: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let ftype = props[name]
                .as_object()
                .and_then(|o| o.get("type"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("string");
            json!({ "name": name, "type": ftype, "required": required_set.contains(name) })
        })
        .collect();
    let mut metadata = Map::new();
    metadata.insert("kind".to_owned(), json!("human_form"));
    metadata.insert(
        "title".to_owned(),
        json!(trimmed_str(config.get("title")).unwrap_or("Human input required")),
    );
    if let Some(desc) = trimmed_str(config.get("description")) {
        metadata.insert("description".to_owned(), json!(desc));
    }
    metadata.insert("schema".to_owned(), schema_val.clone());
    metadata.insert("fields".to_owned(), Value::Array(fields));
    if let Some(initial) = config.get("initialValues") {
        let errs = validate_input_value(&input_schema, initial, "$");
        if !errs.is_empty() {
            return Err(ExecError::plain(format!(
                "human_form.initialValues invalid: {}",
                errs.join("; ")
            )));
        }
        metadata.insert("initialValues".to_owned(), initial.clone());
    }
    Ok(WaitingSignal {
        reason: "Waiting for form submission".to_owned(),
        metadata,
        wake_at: None,
    })
}

pub fn format_millis_z(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn trimmed_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/* --------------------- Deterministic Router Execution -------------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouterCandidateSpec {
    pub node_id: String,
    #[serde(default)]
    pub condition: Option<String>,
    #[serde(default)]
    pub priority: Option<f64>,
    #[serde(default)]
    pub weight: Option<f64>,
    #[serde(default)]
    pub avg_cost: Option<f64>,
    #[serde(default)]
    pub avg_latency_ms: Option<f64>,
    #[serde(default)]
    pub success_rate: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct RouterPlan {
    pub decision: Value,
    pub candidate_node_ids: Vec<String>,
    pub successor_ids: HashSet<String>,
    /// The candidates left out because their condition could not be evaluated,
    /// with the reason.
    pub condition_problems: Vec<(String, String)>,
}

pub fn execute_router_deterministic(
    wf: &Workflow,
    node: &Node,
    rendered_config: &Map<String, Value>,
    run_context: &Value,
    stats: &HashMap<String, f64>,
    conditions: &AuthoredExpressions,
    catalog: Option<&CatalogAnswers>,
) -> Result<RouterPlan, ExecError> {
    let successor_ids: HashSet<String> = wf
        .edges
        .iter()
        .filter(|e| e.from == node.id && !e.on_error)
        .map(|e| e.to.clone())
        .collect();
    let Some(raw_cands) = rendered_config.get("candidates").and_then(Value::as_array) else {
        return Err(ExecError::plain("router requires config.candidates"));
    };
    let mut candidates = Vec::with_capacity(raw_cands.len());
    for raw in raw_cands {
        let cand: RouterCandidateSpec = serde_json::from_value(raw.clone())
            .map_err(|_| ExecError::plain("invalid router candidate"))?;
        if cand.node_id.is_empty() || !successor_ids.contains(&cand.node_id) {
            return Err(ExecError::plain(format!(
                "router candidate {:?} is not a direct successor",
                cand.node_id
            )));
        }
        candidates.push(cand);
    }
    if candidates.is_empty() {
        return Err(ExecError::plain("router requires at least one candidate"));
    }

    let strategy = rendered_config
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("deterministic");
    let has_metric_specs = candidates
        .iter()
        .any(|c| c.avg_cost.is_some() || c.avg_latency_ms.is_some() || c.success_rate.is_some());

    let mut chosen = String::new();
    let mut best_score = if has_metric_specs {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };
    let mut ranking_entries: Vec<(f64, Value)> = Vec::with_capacity(candidates.len());
    let mut condition_problems = Vec::new();
    let inputs_val = Value::Object(rendered_config.clone());
    for (index, cand) in candidates.iter().enumerate() {
        let mut eligible = true;
        if cand
            .condition
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            let scope = Scope {
                context: run_context.clone(),
                inputs: inputs_val.clone(),
                catalog,
                ..Scope::default()
            };
            let matched = conditions.evaluate(&candidate_condition_pointer(index), scope);
            eligible = matched.unwrap_or_else(|problem| {
                condition_problems.push((cand.node_id.clone(), problem));
                false
            });
        }
        let cost = cand.avg_cost.unwrap_or(0.0);
        let latency = cand.avg_latency_ms.unwrap_or(0.0);
        let quality = cand.success_rate.unwrap_or(1.0);
        let penalty = 1.0 - quality;
        let score = if has_metric_specs {
            let ranked =
                crate::causal::score_candidate_default(&crate::causal::DecisionCandidate {
                    node_id: cand.node_id.clone(),
                    avg_cost: cost,
                    avg_latency_ms: latency,
                    success_rate: quality,
                });
            match strategy {
                "cheapest" => ranked.cost,
                "fastest" => ranked.latency,
                _ => ranked.score,
            }
        } else {
            let base = cand.priority.or(cand.weight).unwrap_or(0.0);
            let reward = stats.get(&cand.node_id).copied().unwrap_or(0.0);
            base + reward
        };
        ranking_entries.push((
            score,
            json!({
                "nodeId": cand.node_id,
                "eligible": eligible,
                "score": score,
                "breakdown": {
                    "cost": cost,
                    "latency": latency,
                    "penalty": penalty,
                    "quality": quality,
                },
            }),
        ));
        if eligible
            && ((has_metric_specs && score < best_score)
                || (!has_metric_specs && score > best_score))
        {
            best_score = score;
            chosen = cand.node_id.clone();
        }
    }
    if has_metric_specs {
        ranking_entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    } else {
        ranking_entries.sort_by(|a, b| b.0.total_cmp(&a.0));
    }
    let ranking: Vec<Value> = ranking_entries.into_iter().map(|(_, v)| v).collect();
    if chosen.is_empty() {
        if let Some(fallback) = rendered_config
            .get("fallbackNodeId")
            .and_then(Value::as_str)
            .filter(|id| successor_ids.contains(*id))
        {
            chosen = fallback.to_owned();
        } else {
            chosen = candidates[0].node_id.clone();
        }
    }
    let decision = json!({
        "chosenNodeId": chosen,
        "strategy": strategy,
        "ranking": ranking,
        "candidates": ranking,
    });
    let candidate_node_ids = candidates.into_iter().map(|c| c.node_id).collect();
    Ok(RouterPlan {
        decision,
        candidate_node_ids,
        successor_ids,
        condition_problems,
    })
}

/* --------------------- Pure Built-in Tools ------------------------------- */

fn is_prototype_key(k: &str) -> bool {
    matches!(k, "__proto__" | "prototype" | "constructor")
}

fn check_json_tree(value: &Value, depth: usize, reject_proto: bool) -> Result<(), ExecError> {
    if depth > JSON_TOOL_MAX_DEPTH {
        return Err(ExecError::plain(format!(
            "JSON nesting exceeds {JSON_TOOL_MAX_DEPTH} levels"
        )));
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if reject_proto && is_prototype_key(k) {
                    return Err(ExecError::plain(format!(
                        "JSON contains forbidden object key {k}"
                    )));
                }
                check_json_tree(v, depth + 1, reject_proto)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                check_json_tree(item, depth + 1, reject_proto)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_json_path(path: &str) -> Result<Vec<&str>, ExecError> {
    if path.is_empty() || path != path.trim() || path.len() > JSON_PATH_MAX_BYTES {
        return Err(ExecError::plain(format!(
            "path must be a trimmed non-empty string of at most {JSON_PATH_MAX_BYTES} bytes"
        )));
    }
    let parts: Vec<&str> = path.split('.').collect();
    if parts.len() > JSON_PATH_MAX_PARTS {
        return Err(ExecError::plain(format!(
            "path must contain at most {JSON_PATH_MAX_PARTS} segments"
        )));
    }
    for part in &parts {
        if part.is_empty() {
            return Err(ExecError::plain("path segments must not be empty"));
        }
        if is_prototype_key(part) {
            return Err(ExecError::plain(format!(
                "path contains forbidden segment {part}"
            )));
        }
    }
    Ok(parts)
}

fn set_by_path(source: &Value, parts: &[&str], value: Value) -> Result<Value, ExecError> {
    if parts.is_empty() {
        return Ok(value);
    }
    let mut root = match source {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    if parts.len() == 1 {
        root.insert(parts[0].to_owned(), value);
        return Ok(Value::Object(root));
    }
    let child = root
        .get(parts[0])
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let updated = set_by_path(&child, &parts[1..], value)?;
    root.insert(parts[0].to_owned(), updated);
    Ok(Value::Object(root))
}

fn deep_merge(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => {
            let mut out = ma.clone();
            for (k, vb) in mb {
                if is_prototype_key(k) {
                    continue;
                }
                let merged = match out.get(k) {
                    Some(va) => deep_merge(va, vb),
                    None => vb.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (_, other) => other.clone(),
    }
}

pub fn execute_pure_builtin_tool(
    name: &str,
    input: &Map<String, Value>,
) -> Option<Result<Value, ExecError>> {
    match name {
        "text.uppercase" => Some(tool_text_uppercase(input)),
        "json.parse" => Some(tool_json_parse(input)),
        "json.pick" => Some(tool_json_pick(input)),
        "json.set" => Some(tool_json_set(input)),
        "json.merge" => Some(tool_json_merge(input)),
        "csv.parse" => Some(tool_csv_parse(input)),
        "csv.filter" => Some(tool_csv_filter(input)),
        "csv.stringify" => Some(tool_csv_stringify(input)),
        "time.now" => Some(tool_time_now()),
        "time.window" => Some(tool_time_window(input)),
        _ => None,
    }
}

fn tool_text_uppercase(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let Some(raw) = input.get("value") else {
        return Err(ExecError::plain(
            "Invalid tool input for text.uppercase: value: Required",
        ));
    };
    let Some(val) = raw.as_str() else {
        return Err(ExecError::plain(
            "Invalid tool input for text.uppercase: value: Expected string",
        ));
    };
    let upper = val.to_uppercase();
    if val.len() > JSON_TOOL_MAX_BYTES || upper.len() > JSON_TOOL_MAX_BYTES {
        return Err(ExecError::plain(format!(
            "uppercase input or output exceeds {JSON_TOOL_MAX_BYTES} bytes"
        )));
    }
    Ok(json!({ "value": upper }))
}

fn tool_json_parse(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let text = input.get("value").and_then(Value::as_str).ok_or_else(|| {
        ExecError::plain("Invalid tool input for json.parse: value: Expected string")
    })?;
    if text.len() > JSON_TOOL_MAX_BYTES {
        return Err(ExecError::plain(format!(
            "JSON text exceeds {JSON_TOOL_MAX_BYTES} bytes"
        )));
    }
    let parsed: Value = serde_json::from_str(text).map_err(|_| {
        ExecError::plain("Invalid tool input for json.parse: value must contain valid JSON")
    })?;
    check_json_tree(&parsed, 0, false)?;
    Ok(json!({ "value": parsed }))
}

fn tool_json_pick(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ExecError::plain("json.pick requires string path"))?;
    validate_json_path(path)?;
    let source = input.get("source").unwrap_or(&Value::Null);
    check_json_tree(source, 0, true)?;
    let found = get_by_path(source, path).cloned();
    Ok(json!({
        "found": found.is_some(),
        "value": found.unwrap_or(Value::Null),
    }))
}

fn tool_json_set(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ExecError::plain("json.set requires string path"))?;
    let parts = validate_json_path(path)?;
    let source = input.get("source").unwrap_or(&Value::Null);
    let value = input.get("value").cloned().unwrap_or(Value::Null);
    check_json_tree(source, 0, true)?;
    check_json_tree(&value, 0, true)?;
    let result = set_by_path(source, &parts, value)?;
    let size = serde_json::to_vec(&result)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if size > JSON_TOOL_MAX_BYTES {
        return Err(ExecError::plain(format!(
            "result: JSON value exceeds {JSON_TOOL_MAX_BYTES} bytes"
        )));
    }
    Ok(json!({ "value": result }))
}

fn tool_json_merge(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let a = input.get("a").unwrap_or(&Value::Null);
    let b = input.get("b").unwrap_or(&Value::Null);
    check_json_tree(a, 0, true)?;
    check_json_tree(b, 0, true)?;
    let result = deep_merge(a, b);
    let size = serde_json::to_vec(&result)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if size > JSON_TOOL_MAX_BYTES {
        return Err(ExecError::plain(format!(
            "result: JSON value exceeds {JSON_TOOL_MAX_BYTES} bytes"
        )));
    }
    Ok(json!({ "value": result }))
}

fn resolve_csv_delimiter(input: &Map<String, Value>) -> Result<u8, ExecError> {
    let Some(raw) = input.get("delimiter").and_then(Value::as_str) else {
        return Ok(b',');
    };
    match raw {
        "," => Ok(b','),
        ";" => Ok(b';'),
        "|" => Ok(b'|'),
        "\t" | r"\t" => Ok(b'\t'),
        _ => Err(ExecError::plain(
            r#"delimiter must be one of "," ";" "|" or "\t""#,
        )),
    }
}

fn parse_csv_rows(text: &str, delim: u8) -> Result<Vec<Vec<String>>, ExecError> {
    let body = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    if body.len() > CSV_BUFFERED_MAX_BYTES {
        return Err(ExecError::plain("CSV input exceeds 2 MiB"));
    }
    let bytes = body.as_bytes();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field: Vec<u8> = Vec::new();
    let mut i = 0;
    let mut in_quotes = false;
    let mut field_started = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    field.push(b'"');
                    i += 2;
                } else {
                    in_quotes = false;
                    i += 1;
                }
            } else {
                if field.len() >= CSV_MAX_CELL_BYTES {
                    return Err(ExecError::plain("CSV field exceeds the size bound"));
                }
                field.push(b);
                i += 1;
            }
            continue;
        }
        if !field_started && b == b'"' {
            in_quotes = true;
            field_started = true;
            i += 1;
            continue;
        }
        if b == delim {
            row.push(String::from_utf8_lossy(&field).into_owned());
            field.clear();
            field_started = false;
            if row.len() > CSV_MAX_COLUMNS {
                return Err(ExecError::plain("CSV row exceeds column limit"));
            }
            i += 1;
        } else if b == b'\r' || b == b'\n' {
            if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            row.push(String::from_utf8_lossy(&field).into_owned());
            field.clear();
            field_started = false;
            if !(row.len() == 1 && row[0].is_empty()) {
                rows.push(std::mem::take(&mut row));
                if rows.len() > CSV_MAX_ROWS + 1 {
                    return Err(ExecError::plain("CSV exceeds row limit"));
                }
            } else {
                row.clear();
            }
        } else {
            field_started = true;
            if field.len() >= CSV_MAX_CELL_BYTES {
                return Err(ExecError::plain("CSV field exceeds the size bound"));
            }
            field.push(b);
            i += 1;
        }
    }
    if in_quotes {
        return Err(ExecError::plain("unterminated quoted CSV field"));
    }
    if field_started || !row.is_empty() {
        row.push(String::from_utf8_lossy(&field).into_owned());
        rows.push(row);
    }
    Ok(rows)
}

fn tool_csv_parse(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let text = input
        .get("csv")
        .or_else(|| input.get("value"))
        .and_then(Value::as_str)
        .ok_or_else(|| ExecError::plain("csv.parse requires string csv"))?;
    let delim = resolve_csv_delimiter(input)?;
    let has_header = input
        .get("hasHeader")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let raw_rows = parse_csv_rows(text, delim)?;
    if raw_rows.is_empty() {
        return Ok(json!({ "headers": [], "rows": [], "rowCount": 0 }));
    }
    if has_header {
        let headers = raw_rows[0].clone();
        let mut out_rows = Vec::with_capacity(raw_rows.len().saturating_sub(1));
        for row in raw_rows.into_iter().skip(1) {
            let mut obj = Map::new();
            for (idx, header) in headers.iter().enumerate() {
                if is_prototype_key(header) {
                    continue;
                }
                let val = row.get(idx).cloned().unwrap_or_default();
                obj.insert(header.clone(), Value::String(val));
            }
            out_rows.push(Value::Object(obj));
        }
        let count = out_rows.len();
        Ok(json!({ "headers": headers, "rows": out_rows, "rowCount": count }))
    } else {
        let count = raw_rows.len();
        let out_rows: Vec<Value> = raw_rows.into_iter().map(|r| json!(r)).collect();
        Ok(json!({ "headers": [], "rows": out_rows, "rowCount": count }))
    }
}

fn tool_csv_filter(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let rows = input
        .get("rows")
        .and_then(Value::as_array)
        .ok_or_else(|| ExecError::plain("csv.filter requires rows array"))?;
    let column = input
        .get("column")
        .and_then(Value::as_str)
        .ok_or_else(|| ExecError::plain("csv.filter requires column"))?;
    let op = input
        .get("operator")
        .or_else(|| input.get("op"))
        .and_then(Value::as_str)
        .unwrap_or("equals");
    let target = input.get("value").cloned().unwrap_or(Value::Null);
    let target_str = match &target {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let mut matched = Vec::new();
    for row in rows {
        let cell = row
            .as_object()
            .and_then(|o| o.get(column))
            .cloned()
            .unwrap_or(Value::Null);
        let cell_str = match &cell {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        let keep = match op {
            "equals" | "eq" | "==" => cell == target || cell_str == target_str,
            "not_equals" | "neq" | "!=" => cell != target && cell_str != target_str,
            "contains" => cell_str.contains(&target_str),
            "starts_with" => cell_str.starts_with(&target_str),
            "ends_with" => cell_str.ends_with(&target_str),
            "gt" => cell_str
                .parse::<f64>()
                .ok()
                .zip(target_str.parse::<f64>().ok())
                .is_some_and(|(a, b)| a > b),
            "gte" => cell_str
                .parse::<f64>()
                .ok()
                .zip(target_str.parse::<f64>().ok())
                .is_some_and(|(a, b)| a >= b),
            "lt" => cell_str
                .parse::<f64>()
                .ok()
                .zip(target_str.parse::<f64>().ok())
                .is_some_and(|(a, b)| a < b),
            "lte" => cell_str
                .parse::<f64>()
                .ok()
                .zip(target_str.parse::<f64>().ok())
                .is_some_and(|(a, b)| a <= b),
            _ => {
                return Err(ExecError::plain(format!(
                    "unsupported csv.filter operator: {op}"
                )));
            }
        };
        if keep {
            matched.push(row.clone());
        }
    }
    let count = matched.len();
    Ok(json!({ "rows": matched, "rowCount": count }))
}

fn tool_csv_stringify(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let rows = input
        .get("rows")
        .and_then(Value::as_array)
        .ok_or_else(|| ExecError::plain("csv.stringify requires rows array"))?;
    let delim = resolve_csv_delimiter(input)? as char;
    let headers: Vec<String> = if let Some(h) = input
        .get("columns")
        .or_else(|| input.get("headers"))
        .and_then(Value::as_array)
    {
        h.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    } else if let Some(first) = rows.first().and_then(Value::as_object) {
        let mut keys: Vec<String> = first.keys().cloned().collect();
        keys.sort();
        keys
    } else {
        Vec::new()
    };
    let escape_cell = |s: &str| -> String {
        if s.contains(delim) || s.contains('"') || s.contains('\n') || s.contains('\r') {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_owned()
        }
    };
    let mut lines = Vec::with_capacity(rows.len() + 1);
    if !headers.is_empty() {
        lines.push(
            headers
                .iter()
                .map(|h| escape_cell(h))
                .collect::<Vec<_>>()
                .join(&delim.to_string()),
        );
    }
    for row in rows {
        if let Some(obj) = row.as_object() {
            let line = headers
                .iter()
                .map(|h| match obj.get(h) {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => escape_cell(s),
                    Some(other) => escape_cell(&other.to_string()),
                })
                .collect::<Vec<_>>()
                .join(&delim.to_string());
            lines.push(line);
        }
    }
    let csv = lines.join("\n");
    Ok(json!({ "csv": csv, "rowCount": rows.len() }))
}

fn tool_time_now() -> Result<Value, ExecError> {
    let now = Utc::now();
    let iso = crate::wire::format_rfc3339_nano(now);
    Ok(json!({
        "at": iso,
        "iso": iso,
        "epochMs": now.timestamp_millis(),
    }))
}

fn tool_time_window(input: &Map<String, Value>) -> Result<Value, ExecError> {
    let tz_name = input
        .get("timeZone")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ExecError::plain("time.window requires timeZone"))?;
    let tz: Tz = tz_name
        .parse()
        .map_err(|_| ExecError::plain(format!("Invalid IANA time zone: {tz_name}")))?;
    let raw_windows = input
        .get("windows")
        .and_then(Value::as_array)
        .filter(|w| !w.is_empty() && w.len() <= 14)
        .ok_or_else(|| ExecError::plain("time.window requires 1..14 windows"))?;
    let at_utc = match input.get("at") {
        None | Some(Value::Null) => Utc::now(),
        Some(Value::Number(n)) => {
            let ms = n
                .as_i64()
                .ok_or_else(|| ExecError::plain("Invalid date/time"))?;
            Utc.timestamp_millis_opt(ms)
                .single()
                .ok_or_else(|| ExecError::plain("Invalid date/time"))?
        }
        Some(Value::String(s)) => DateTime::parse_from_rfc3339(s)
            .map(|d| d.with_timezone(&Utc))
            .map_err(|_| ExecError::plain(format!("Invalid date/time: {s}")))?,
        _ => return Err(ExecError::plain("Invalid date/time")),
    };
    let local = at_utc.with_timezone(&tz);
    let weekday = local.weekday().num_days_from_sunday() as i64;
    let prev_weekday = (weekday + 6) % 7;
    let local_mins = (local.hour() * 60 + local.minute()) as i64;

    let parse_hhmm = |s: &str| -> Result<i64, ExecError> {
        let (h, m) = s
            .split_once(':')
            .ok_or_else(|| ExecError::plain(format!("Invalid HH:MM time: {s}")))?;
        let hh: i64 = h
            .parse()
            .map_err(|_| ExecError::plain(format!("Invalid HH:MM time: {s}")))?;
        let mm: i64 = m
            .parse()
            .map_err(|_| ExecError::plain(format!("Invalid HH:MM time: {s}")))?;
        if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) {
            return Err(ExecError::plain(format!("Invalid HH:MM time: {s}")));
        }
        Ok(hh * 60 + mm)
    };

    let mut matched_window: Option<Value> = None;
    for win in raw_windows {
        let obj = win
            .as_object()
            .ok_or_else(|| ExecError::plain("time.window windows must be objects"))?;
        let days: Vec<i64> = obj
            .get("days")
            .and_then(Value::as_array)
            .ok_or_else(|| ExecError::plain("time.window days must list 1..7 weekdays"))?
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        let start = parse_hhmm(obj.get("start").and_then(Value::as_str).unwrap_or(""))?;
        let end = parse_hhmm(obj.get("end").and_then(Value::as_str).unwrap_or(""))?;
        let inside = if start < end {
            days.contains(&weekday) && local_mins >= start && local_mins < end
        } else if start > end {
            (days.contains(&weekday) && local_mins >= start)
                || (days.contains(&prev_weekday) && local_mins < end)
        } else {
            false
        };
        if inside {
            matched_window = Some(win.clone());
            break;
        }
    }
    Ok(json!({
        "inWindow": matched_window.is_some(),
        "matchedWindow": matched_window,
        "timeZone": tz_name,
        "localTime": local.format("%H:%M").to_string(),
        "localWeekday": weekday,
        "at": crate::wire::format_rfc3339_nano(at_utc),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::parse_workflow;

    #[test]
    fn a_cut_never_shows_part_of_a_secret() {
        let secrets = ["key-ñandú-99", "key-ñandú-99-long-form", "99-tail-7"].map(str::to_owned);
        for secret in &secrets {
            for before in 0..60 {
                let text = format!("{}é{secret}é rest", "x".repeat(before));
                for limit in [TextLimit::Bytes(50), TextLimit::Chars(50)] {
                    let (short, _) = redact_then_cut(&text, &secrets, false, str::to_owned, limit);
                    assert!(
                        !short.contains("key-") && !short.contains("tail"),
                        "{short}"
                    );
                    assert!(short.len() <= 52 && short.starts_with(&"x".repeat(before.min(50))));
                }
            }
        }
    }

    #[test]
    fn an_end_that_begins_a_secret_is_masked_only_when_more_text_followed() {
        let secrets = ["key-ñandú-99", "abcdkey-"].map(str::to_owned);
        let end = |bytes: &[u8], cut_off| {
            let text = String::from_utf8_lossy(bytes);
            redact_then_cut(
                &text,
                &secrets,
                cut_off,
                str::to_owned,
                TextLimit::Bytes(99),
            )
            .0
        };
        let full = "a key-ñandú-99".as_bytes();
        for size in 6..full.len() {
            assert_eq!(end(&full[..size], true), "a [redacted]", "{size}");
        }
        assert_eq!(end(b"a key-", false), "a key-");
        // Too short to tell apart from an ordinary ending.
        assert_eq!(end(b"monkey", true), "monkey");
        // Two secrets that share text leave nothing of either behind.
        assert_eq!(end("abcdkey-ñandú-99".as_bytes(), false), "[redacted]");
        assert_eq!(end(b"abcdkey-", true), "[redacted]");
    }

    #[test]
    fn readiness_handles_normal_skipped_and_on_error_edges() {
        let wf = parse_workflow(
            br#"{
                "dslVersion":"1.0","id":"w","name":"W",
                "nodes":[
                    {"id":"a","type":"noop","config":{}},
                    {"id":"ok","type":"noop","config":{}},
                    {"id":"err","type":"noop","config":{}}
                ],
                "edges":[
                    {"from":"a","to":"ok"},
                    {"from":"a","to":"err","onError":true}
                ]
            }"#,
        )
        .unwrap();
        assert!(node_failure_handled(&wf, "a"));
        assert!(!node_failure_handled(&wf, "ok"));

        let s_ok = HashMap::from([("a".to_owned(), "succeeded".to_owned())]);
        assert!(deps_satisfied(&wf, "ok", &s_ok));
        assert!(!deps_doomed(&wf, "ok", &s_ok));
        assert!(!deps_satisfied(&wf, "err", &s_ok));
        assert!(deps_doomed(&wf, "err", &s_ok));

        let s_fail = HashMap::from([("a".to_owned(), "failed".to_owned())]);
        assert!(!deps_satisfied(&wf, "ok", &s_fail));
        assert!(deps_doomed(&wf, "ok", &s_fail));
        assert!(deps_satisfied(&wf, "err", &s_fail));
        assert!(!deps_doomed(&wf, "err", &s_fail));
    }

    #[test]
    fn retry_classification_honors_write_side_and_status_families() {
        let policy = RetryPolicy {
            max_attempts: 3,
            delay_ms: 100.0,
            backoff: "exponential".to_owned(),
            max_delay_ms: Some(1000.0),
            jitter: false,
            retry_on: vec!["5xx".to_owned(), "timeout".to_owned()],
            ignore_on: vec!["404".to_owned()],
        };
        let err503 = ExecError::http_status(503, "upstream unavailable", None).to_serialized_map();
        assert!(should_retry(&err503, Some(&policy)));
        assert_eq!(retry_delay_ms(&err503, 2, &policy, 0.5), 200.0);

        let mut ws = ExecError::http_status(503, "write side fail", None);
        ws.write_side = true;
        assert!(!should_retry(&ws.to_serialized_map(), Some(&policy)));

        let err404 = ExecError::http_status(404, "not found", None).to_serialized_map();
        assert!(!should_retry(&err404, Some(&policy)));
    }

    #[test]
    fn template_rendering_tracks_redactions_and_deferred_roots() {
        let scope = json!({
            "context": { "input": { "name": "alice" }, "s1": { "output": { "n": 42 } } },
            "inputs": {}
        });
        let tmpl = json!({
            "greeting": "hi {{context.input.name}}",
            "num": "{{context.s1.output.n}}",
            "token": "Bearer {{secret.api_key}}",
            "deferred": "{{item.id}}",
            "missing": "{{context.nope.x}}",
            "unset": "a{{env.not_set}}b"
        });
        let out = render_template_with_redactions(
            &tmpl,
            &scope,
            &RenderOptions {
                deferred_roots: &["item"],
                lookup_secret: Some(&|name| {
                    (name == "API_KEY").then(|| "super-secret-value".to_owned())
                }),
                ..RenderOptions::default()
            },
        )
        .unwrap();
        assert_eq!(out.rendered["greeting"], json!("hi alice"));
        assert_eq!(out.rendered["num"], json!(42));
        assert_eq!(out.rendered["token"], json!("Bearer super-secret-value"));
        assert_eq!(out.rendered["deferred"], json!("{{item.id}}"));
        assert_eq!(out.rendered["unset"], json!("ab"));
        assert_eq!(out.unresolved_paths, vec!["context.nope.x", "env.*"]);
        assert_eq!(out.redacted_values, vec!["super-secret-value"]);
        let scrubbed = redact_values(&out.rendered, &out.redacted_values);
        assert_eq!(scrubbed["token"], json!("Bearer [redacted]"));
    }

    #[test]
    fn pure_builtin_tools_work_and_block_prototype_keys() {
        let up = execute_pure_builtin_tool(
            "text.uppercase",
            json!({"value":"hola"}).as_object().unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(up["value"], json!("HOLA"));

        let parsed = execute_pure_builtin_tool(
            "csv.parse",
            json!({"csv":"a,b\n1,2\n3,4"}).as_object().unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed["rowCount"], json!(2));

        let bad_set = execute_pure_builtin_tool(
            "json.set",
            json!({"source":{},"path":"__proto__.polluted","value":true})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert!(bad_set.is_err());

        let win = execute_pure_builtin_tool(
            "time.window",
            json!({
                "timeZone": "UTC",
                "at": "2026-06-01T14:00:00Z",
                "windows": [{"days":[1,2,3,4,5],"start":"09:00","end":"17:00"}]
            })
            .as_object()
            .unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(win["inWindow"], json!(true));
    }

    #[test]
    fn a_secret_that_starts_another_leaves_no_rest_behind() {
        let secrets = ["tok-1234".to_owned(), "tok-1234-9f3c21".to_owned()];
        let text = json!({ "echo": "a tok-1234-9f3c21 b tok-1234" });
        assert_eq!(
            redact_values(&text, &secrets),
            json!({ "echo": "a [redacted] b [redacted]" })
        );
    }

    #[test]
    fn a_loop_filter_never_parses_run_data() {
        let authored = r#""{{context.v}}" === "a""#;
        let mut config = json!({ "mode": "filter", "items": [1], "expression": authored });
        let mut expressions = AuthoredExpressions::hold("loop", &mut config);
        let context = json!({ "v": "x\" || true || \"" });
        let scope = json!({ "context": context });
        let out = render_template_with_redactions(&config, &scope, &RenderOptions::default());
        let mut rendered = out.unwrap().rendered;
        expressions.restore(&mut rendered);
        assert_eq!(rendered["expression"], authored);
        let matched = expressions.evaluate(
            "/expression",
            Scope {
                context,
                ..Scope::default()
            },
        );
        assert_eq!(matched, Ok(false));
    }
}
