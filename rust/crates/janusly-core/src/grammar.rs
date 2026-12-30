use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde_json::{Map, Value};

const MAX_EXPRESSION_DEPTH: usize = 32;
const MAX_CALL_DEPTH: usize = 16;
const MAX_GLOB_PATTERN_CHARS: usize = 256;
const MAX_GLOB_VALUE_CHARS: usize = 16_384;
pub const MAX_CATALOG_PATH_SEGMENTS: usize = 3;
const MAX_CATALOG_PATH_BYTES: usize = 256;
const MAX_CATALOG_KEY_RUNES: usize = 128;

static SINGLE_REF_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\{\{\s*([^}]+?)\s*\}\}\s*$").expect("valid single ref"));
static MULTI_REF_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([^}]+?)\s*\}\}").expect("valid multi ref"));
static TEMPLATE_PLACEHOLDER_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{(\d+)\}\}").expect("valid placeholder"));
static SAFE_PATH_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(context|inputs)(\.[A-Za-z0-9_$-]+|\[\d+\])*$").expect("valid safe path")
});
static NUMBER_LITERAL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-?\d+(\.\d+)?$").expect("valid number literal"));
static PATH_INDEX_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(\d+)\]").expect("valid path index"));
static JS_DECIMAL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$").expect("valid js decimal")
});
static WORD_OPERATOR_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)[\s\x{0b}\x{85}\p{Z}"')\]](and|or)[\s\x{0b}\x{85}\p{Z}"'(\[!]"#)
        .expect("valid word op")
});
static CATALOG_SUFFIX_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\.[A-Za-z0-9][A-Za-z0-9_-]*)+$").expect("valid suffix"));
static TEMPLATE_PATH_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z_][A-Za-z0-9_$-]*(\.[A-Za-z0-9_$-]+|\[\d+\])*$").expect("valid tpl path")
});
static CATALOG_SLUG_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").expect("valid catalog slug"));
static CATALOG_SEGMENT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$").expect("valid catalog segment")
});
static TEMPLATE_CALL_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*(?:catalog|coalesce)\(").expect("valid call open"));
static SENSITIVE_KEY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?i:secret|password|token)((?-i:$|[_-].*|[A-Z].*))$|^(?i)(api[_-]?key|authorization|cookie|x-api-key|client[_-]?secret|private[_-]?key|(api|access|refresh|id)[_-]?token|x-auth-token|set-cookie|proxy-authorization|credentials|passwd|api[_-]?secret)$",
    )
    .expect("valid sensitive key pattern")
});

const COMPARISON_OPERATORS: [&str; 12] = [
    "===",
    "!==",
    ">=",
    "<=",
    "==",
    "!=",
    ">",
    "<",
    "contains",
    "startsWith",
    "matches",
    "in",
];

fn is_word_comparison_op(op: &str) -> bool {
    matches!(op, "contains" | "startsWith" | "matches" | "in")
}

fn is_prototype_key(k: &str) -> bool {
    matches!(k, "__proto__" | "constructor" | "prototype")
}

pub fn is_sensitive_key(key: &str) -> bool {
    SENSITIVE_KEY_PATTERN.is_match(key)
}

pub fn whole_template_reference(value: &str) -> Option<&str> {
    let caps = SINGLE_REF_PATTERN.captures(value)?;
    let expr = caps.get(1)?.as_str().trim();
    if expr.is_empty() { None } else { Some(expr) }
}

pub fn has_control_chars(s: &str) -> bool {
    s.chars()
        .any(|r| r.is_control() || matches!(r, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
}

pub fn validate_catalog_slug(label: &str, slug: &str) -> Result<(), String> {
    if !CATALOG_SLUG_PATTERN.is_match(slug) {
        return Err(format!(
            "{label} must match {}",
            CATALOG_SLUG_PATTERN.as_str()
        ));
    }
    Ok(())
}

pub fn validate_catalog_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.trim() != key {
        return Err(
            "externalKey must be non-empty without leading or trailing whitespace".to_owned(),
        );
    }
    if key.chars().count() > MAX_CATALOG_KEY_RUNES {
        return Err(format!(
            "externalKey must be at most {MAX_CATALOG_KEY_RUNES} characters"
        ));
    }
    if has_control_chars(key) {
        return Err("externalKey must not contain control characters".to_owned());
    }
    Ok(())
}

pub fn validate_catalog_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Ok(());
    }
    if path.len() > MAX_CATALOG_PATH_BYTES {
        return Err(format!(
            "lookup path exceeds {MAX_CATALOG_PATH_BYTES} bytes"
        ));
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.len() > MAX_CATALOG_PATH_SEGMENTS {
        return Err(format!(
            "path has {} segments (max {} relation hops plus 1 attribute)",
            segments.len(),
            MAX_CATALOG_PATH_SEGMENTS - 1
        ));
    }
    for seg in segments {
        if !CATALOG_SEGMENT_PATTERN.is_match(seg) || is_prototype_key(seg) {
            return Err(format!("invalid path segment {seg:?}"));
        }
    }
    Ok(())
}

/* --------------------- JS Value Semantics --------------------------------- */

#[derive(Debug, Clone)]
pub enum ExprValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<ExprValue>),
    Object(Map<String, Value>),
}

impl ExprValue {
    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => Self::Number(n.as_f64().unwrap_or(f64::NAN)),
            Value::String(s) => Self::String(s.clone()),
            Value::Array(arr) => Self::Array(arr.iter().map(Self::from_json).collect()),
            Value::Object(map) => Self::Object(map.clone()),
        }
    }

    /// `None` for what JSON cannot hold.
    fn into_json(self) -> Option<Value> {
        match self {
            Self::Undefined => None,
            Self::Null => Some(Value::Null),
            Self::Bool(b) => Some(Value::Bool(b)),
            Self::Number(n) if n == n.trunc() && n.abs() < 9e15 => Some(Value::from(n as i64)),
            Self::Number(n) => serde_json::Number::from_f64(n).map(Value::Number),
            Self::String(s) => Some(Value::String(s)),
            Self::Array(items) => items.into_iter().map(Self::into_json).collect(),
            Self::Object(map) => Some(Value::Object(map)),
        }
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Self::Undefined)
    }

    pub fn js_truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::String(s) => !s.is_empty(),
            Self::Array(_) | Self::Object(_) => true,
        }
    }
}

fn strict_equals(left: &ExprValue, right: &ExprValue) -> bool {
    match (left, right) {
        (ExprValue::Undefined, ExprValue::Undefined) => true,
        (ExprValue::Null, ExprValue::Null) => true,
        (ExprValue::Bool(a), ExprValue::Bool(b)) => a == b,
        (ExprValue::Number(a), ExprValue::Number(b)) => a == b,
        (ExprValue::String(a), ExprValue::String(b)) => a == b,
        _ => false,
    }
}

fn numbers_equal(a: f64, b: f64) -> bool {
    !a.is_nan() && !b.is_nan() && a == b
}

fn loose_equals(left: &ExprValue, right: &ExprValue) -> bool {
    let l_nilish = matches!(left, ExprValue::Null | ExprValue::Undefined);
    let r_nilish = matches!(right, ExprValue::Null | ExprValue::Undefined);
    if l_nilish || r_nilish {
        return l_nilish && r_nilish;
    }
    if let ExprValue::Bool(b) = left {
        return loose_equals(&ExprValue::Number(if *b { 1.0 } else { 0.0 }), right);
    }
    if let ExprValue::Bool(b) = right {
        return loose_equals(left, &ExprValue::Number(if *b { 1.0 } else { 0.0 }));
    }
    match (left, right) {
        (ExprValue::Number(a), ExprValue::Number(b)) => numbers_equal(*a, *b),
        (ExprValue::Number(a), ExprValue::String(b)) => numbers_equal(*a, js_number(b)),
        (ExprValue::String(a), ExprValue::String(b)) => a == b,
        (ExprValue::String(a), ExprValue::Number(b)) => numbers_equal(js_number(a), *b),
        _ => false,
    }
}

pub fn js_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if t.len() > 2 && t.starts_with('0') {
        let base = match t.as_bytes()[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if base != 0 {
            return u64::from_str_radix(&t[2..], base)
                .map(|n| n as f64)
                .unwrap_or(f64::NAN);
        }
    }
    if !JS_DECIMAL_PATTERN.is_match(t) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

pub fn js_string_num(t: f64) -> String {
    if t.is_nan() {
        return "NaN".to_owned();
    }
    if t.is_infinite() {
        return if t.is_sign_positive() {
            "Infinity".to_owned()
        } else {
            "-Infinity".to_owned()
        };
    }
    if t == t.trunc() && t.abs() < 1e21 {
        if t == 0.0 {
            return "0".to_owned();
        }
        return format!("{t:.0}");
    }
    format!("{t}")
}

fn format_interpolated_json(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        Value::Number(n) => js_string_num(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(v).unwrap_or_default(),
    }
}

fn utf16_compare(a: &str, b: &str) -> i32 {
    let mut ua = a.encode_utf16();
    let mut ub = b.encode_utf16();
    loop {
        match (ua.next(), ub.next()) {
            (Some(ca), Some(cb)) => {
                if ca < cb {
                    return -1;
                }
                if ca > cb {
                    return 1;
                }
            }
            (None, Some(_)) => return -1,
            (Some(_), None) => return 1,
            (None, None) => return 0,
        }
    }
}

/* --------------------- Expression Validation & Evaluation ----------------- */

#[derive(Debug, Clone)]
pub struct ExpressionValidationResult {
    pub valid: bool,
    pub message: String,
    pub code: &'static str,
    pub token: String,
    syntax: bool,
}

impl ExpressionValidationResult {
    pub fn syntax_error(&self) -> bool {
        !self.valid && (self.syntax || self.code != "invalid_expression")
    }
}

#[derive(Debug)]
struct ExprError {
    message: String,
    syntax: bool,
}

impl ExprError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            syntax: false,
        }
    }
    fn syntax(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            syntax: true,
        }
    }
}

#[derive(Clone, Copy)]
enum LiteralMode {
    AnyQuoted,
    SingleLiteral,
    Stored,
}

impl LiteralMode {
    fn matches(self, s: &str) -> bool {
        match self {
            Self::AnyQuoted => is_quoted(s),
            Self::SingleLiteral => is_single_literal(s),
            Self::Stored => {
                is_single_literal(s) || (is_quoted(s) && word_operator_hint(s).is_empty())
            }
        }
    }
}

/// The entry type, key and path of one `catalog()` call.
pub type CatalogRef = (String, String, String);

/// Catalog answers fetched so far. Evaluation is synchronous, so a call whose
/// answer is not here fails and leaves it in `missing`: the caller fetches it
/// and evaluates again. One set of answers is one snapshot of the catalog.
#[derive(Default)]
pub struct CatalogAnswers {
    known: HashMap<CatalogRef, Result<Option<Value>, String>>,
    missing: Mutex<Option<CatalogRef>>,
}

impl CatalogAnswers {
    pub fn insert(&mut self, call: CatalogRef, answer: Result<Option<Value>, String>) {
        self.known.insert(call, answer);
    }

    pub fn take_missing(&self) -> Option<CatalogRef> {
        self.missing.lock().ok()?.take()
    }

    fn lookup(&self, call: CatalogRef) -> Result<Option<Value>, String> {
        if let Some(answer) = self.known.get(&call) {
            return answer.clone();
        }
        if let Ok(mut missing) = self.missing.lock() {
            *missing = Some(call);
        }
        Err("catalog lookup pending".to_owned())
    }
}

/// An external key from run data, where an id such as 123 is a JSON number.
fn catalog_key(value: &ExprValue) -> Option<String> {
    match value {
        ExprValue::String(s) if !s.is_empty() => Some(s.clone()),
        ExprValue::Number(n) if n.is_finite() => Some(js_string_num(*n)),
        _ => None,
    }
}

pub struct Scope<'a> {
    pub context: Value,
    pub inputs: Value,
    pub template_values: Option<&'a [Value]>,
    /// Also reads an unquoted `{{...}}` whose value is a literal.
    pub bare_templates: bool,
    /// Without it every `catalog()` call reads as not found.
    pub catalog: Option<&'a CatalogAnswers>,
    pub catalog_refused: Option<String>,
}

impl Default for Scope<'_> {
    fn default() -> Self {
        Self {
            context: Value::Object(Map::new()),
            inputs: Value::Object(Map::new()),
            template_values: None,
            bare_templates: false,
            catalog: None,
            catalog_refused: None,
        }
    }
}

struct EvalCtx<'a> {
    scope: &'a Scope<'a>,
    literal_mode: LiteralMode,
    templates: Vec<String>,
}

impl EvalCtx<'_> {
    fn unmask(&self, text: &str, authored: bool) -> String {
        if self.templates.is_empty() {
            return text.to_owned();
        }
        TEMPLATE_PLACEHOLDER_PATTERN
            .replace_all(text, |caps: &regex::Captures<'_>| {
                let whole = caps.get(0).map(|m| m.as_str()).unwrap_or("");
                let idx = caps
                    .get(1)
                    .and_then(|m| m.as_str().parse::<usize>().ok())
                    .unwrap_or(usize::MAX);
                if idx >= self.templates.len() {
                    return whole.to_owned();
                }
                if !authored
                    && let Some(vals) = self.scope.template_values
                    && idx < vals.len()
                {
                    return format_interpolated_json(&vals[idx]);
                }
                self.templates[idx].clone()
            })
            .into_owned()
    }

    /// The value of a token that is one unquoted `{{...}}`. Text that is not a
    /// literal has no value: it is never read as a path or a call.
    fn bare_template(&self, token: &str) -> Option<ExprValue> {
        let values = self
            .scope
            .template_values
            .filter(|_| self.scope.bare_templates)?;
        let caps = TEMPLATE_PLACEHOLDER_PATTERN.captures(token)?;
        if caps.get(0)?.as_str() != token {
            return None;
        }
        let value = values.get(caps.get(1)?.as_str().parse::<usize>().ok()?)?;
        if value.is_array() {
            return Some(ExprValue::from_json(value));
        }
        let text = format_interpolated_json(value);
        match text.trim() {
            "true" => Some(ExprValue::Bool(true)),
            "false" => Some(ExprValue::Bool(false)),
            "null" => Some(ExprValue::Null),
            number if NUMBER_LITERAL_PATTERN.is_match(number) => {
                Some(ExprValue::Number(js_number(number)))
            }
            _ => None,
        }
    }
}

pub fn evaluate_expression(expression: &str, scope: &Scope<'_>) -> Result<bool, String> {
    evaluate_internal(expression, scope, LiteralMode::AnyQuoted, false).map_err(|e| e.message)
}

pub fn validate_expression(expression: &str) -> ExpressionValidationResult {
    validate_with(expression, LiteralMode::SingleLiteral)
}

pub fn validate_stored_expression(expression: &str) -> ExpressionValidationResult {
    validate_with(expression, LiteralMode::Stored)
}

pub fn domain_validator(expression: &str) -> (bool, String) {
    let r = validate_expression(expression);
    (r.valid, r.message)
}

pub fn stored_domain_validator(expression: &str) -> (bool, String) {
    let r = validate_stored_expression(expression);
    (r.valid, r.message)
}

fn validate_with(expression: &str, mode: LiteralMode) -> ExpressionValidationResult {
    let empty = Scope::default();
    match evaluate_internal(expression, &empty, mode, true) {
        Ok(_) => ExpressionValidationResult {
            valid: true,
            message: String::new(),
            code: "",
            token: String::new(),
            syntax: false,
        },
        Err(err) => {
            if err.message == "Expression cannot be empty" {
                return ExpressionValidationResult {
                    valid: false,
                    message: err.message,
                    code: "empty_expression",
                    token: String::new(),
                    syntax: err.syntax,
                };
            }
            if err.message == "Expression value cannot be empty" {
                return ExpressionValidationResult {
                    valid: false,
                    message: err.message,
                    code: "empty_value",
                    token: String::new(),
                    syntax: err.syntax,
                };
            }
            if let Some(token) = err.message.strip_prefix("Unsupported expression token: ") {
                let hint = word_operator_hint(token);
                return ExpressionValidationResult {
                    valid: false,
                    message: format!("{}{hint}", err.message),
                    code: "unsupported_token",
                    token: token.to_owned(),
                    syntax: err.syntax,
                };
            }
            ExpressionValidationResult {
                valid: false,
                message: err.message,
                code: "invalid_expression",
                token: String::new(),
                syntax: err.syntax,
            }
        }
    }
}

fn mask_templates(expression: &str) -> (String, Vec<String>) {
    let mut spans = Vec::new();
    let masked = MULTI_REF_PATTERN
        .replace_all(expression, |caps: &regex::Captures<'_>| {
            let span = caps.get(0).map(|m| m.as_str()).unwrap_or("").to_owned();
            let idx = spans.len();
            spans.push(span);
            format!("{{{{{idx}}}}}")
        })
        .into_owned();
    (masked, spans)
}

fn evaluate_internal(
    expression: &str,
    scope: &Scope<'_>,
    literal_mode: LiteralMode,
    validate_only: bool,
) -> Result<bool, ExprError> {
    let (masked, templates) = mask_templates(expression);
    let ctx = EvalCtx {
        scope,
        literal_mode,
        templates,
    };
    match evaluate_masked(&masked, &ctx, validate_only) {
        Ok(v) => Ok(v),
        Err(mut err) => {
            let unmasked = ctx.unmask(&err.message, true);
            err.message = unmasked;
            Err(err)
        }
    }
}

fn exceeds_expression_depth(expression: &str) -> bool {
    let bytes = expression.as_bytes();
    let mut depth = 0_i32;
    let mut quote = 0_u8;
    for (i, &ch) in bytes.iter().enumerate() {
        if (ch == b'"' || ch == b'\'') && !is_escaped(expression, i) {
            if quote == ch {
                quote = 0;
            } else if quote == 0 {
                quote = ch;
            }
        }
        if quote != 0 || ch == b'"' || ch == b'\'' {
            continue;
        }
        match ch {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth > MAX_EXPRESSION_DEPTH as i32 {
            return true;
        }
    }
    false
}

fn err_nesting_too_deep() -> ExprError {
    ExprError::syntax(format!(
        "Expression nesting exceeds maximum depth {MAX_EXPRESSION_DEPTH}"
    ))
}

fn word_operator_hint(token: &str) -> String {
    let Some(caps) = WORD_OPERATOR_PATTERN.captures(token) else {
        return String::new();
    };
    let word = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    let symbol = if word.eq_ignore_ascii_case("or") {
        "||"
    } else {
        "&&"
    };
    format!(" (use {symbol} instead of {word:?})")
}

fn evaluate_masked(
    expression: &str,
    ctx: &EvalCtx<'_>,
    validate_only: bool,
) -> Result<bool, ExprError> {
    if exceeds_expression_depth(expression) {
        return Err(err_nesting_too_deep());
    }
    let trimmed = strip_outer_parens(expression.trim());
    if trimmed.is_empty() {
        return Err(ExprError::new("Expression cannot be empty"));
    }
    let val = evaluate_boolean(trimmed, ctx, validate_only, 0)?;
    Ok(val.js_truthy())
}

fn evaluate_boolean(
    expression: &str,
    ctx: &EvalCtx<'_>,
    validate_only: bool,
    depth: usize,
) -> Result<ExprValue, ExprError> {
    if depth > MAX_EXPRESSION_DEPTH {
        return Err(err_nesting_too_deep());
    }
    let or_parts = split_top_level(expression, "||");
    if or_parts.len() > 1 {
        let mut result = false;
        for part in or_parts {
            let v = evaluate_boolean(part, ctx, validate_only, depth)?;
            if v.js_truthy() {
                result = true;
                if !validate_only {
                    return Ok(ExprValue::Bool(true));
                }
            }
        }
        return Ok(ExprValue::Bool(result));
    }
    let and_parts = split_top_level(expression, "&&");
    if and_parts.len() > 1 {
        let mut result = true;
        for part in and_parts {
            let v = evaluate_boolean(part, ctx, validate_only, depth)?;
            if !v.js_truthy() {
                result = false;
                if !validate_only {
                    return Ok(ExprValue::Bool(false));
                }
            }
        }
        return Ok(ExprValue::Bool(result));
    }

    let bare = expression.trim();
    let trimmed = strip_outer_parens(bare);
    if trimmed != bare {
        return evaluate_boolean(trimmed, ctx, validate_only, depth + 1);
    }
    if let Some(rest) = trimmed.strip_prefix('!') {
        let inner = evaluate_boolean(rest, ctx, validate_only, depth + 1)?;
        return Ok(ExprValue::Bool(!inner.js_truthy()));
    }
    if trimmed == "true" {
        return Ok(ExprValue::Bool(true));
    }
    if trimmed == "false" {
        return Ok(ExprValue::Bool(false));
    }

    for op in COMPARISON_OPERATORS {
        let Some((lhs, rhs)) = split_comparison(trimmed, op) else {
            continue;
        };
        let left = read_value_depth(lhs, ctx, validate_only, 0)?;
        let right = read_value_depth(rhs, ctx, validate_only, 0)?;
        let res = match op {
            "===" => strict_equals(&left, &right),
            "!==" => !strict_equals(&left, &right),
            "==" => loose_equals(&left, &right),
            "!=" => !loose_equals(&left, &right),
            ">" | "<" | ">=" | "<=" => compare_ordered(&left, &right, op, validate_only)?,
            "contains" => contains_value(&left, &right, validate_only)?,
            "startsWith" => starts_with_value(&left, &right, validate_only)?,
            "matches" => matches_value(&left, &right, validate_only)?,
            "in" => is_value_in(&left, &right, validate_only)?,
            _ => false,
        };
        return Ok(ExprValue::Bool(res));
    }

    read_value_depth(trimmed, ctx, validate_only, 0)
}

fn read_value_depth(
    token: &str,
    ctx: &EvalCtx<'_>,
    validate_only: bool,
    depth: usize,
) -> Result<ExprValue, ExprError> {
    let trimmed = strip_outer_parens(token.trim());
    if trimmed.is_empty() {
        return Err(ExprError::new("Expression value cannot be empty"));
    }
    match trimmed {
        "true" => return Ok(ExprValue::Bool(true)),
        "false" => return Ok(ExprValue::Bool(false)),
        "null" => return Ok(ExprValue::Null),
        _ => {}
    }

    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let parts = split_array_items(trimmed);
        let read = |part: &str| {
            let token = strip_outer_parens(part.trim());
            // An array has no place among primitive items.
            let value = ctx
                .bare_template(token)
                .filter(|v| !matches!(v, ExprValue::Array(_)));
            if let Some(value) = value {
                return Ok(value);
            }
            let item = read_primitive_array_item(part, &|s| ctx.literal_mode.matches(s))?;
            Ok(match item {
                ExprValue::String(text) => ExprValue::String(ctx.unmask(&text, false)),
                item => item,
            })
        };
        let items: Result<Vec<_>, ExprError> = parts.into_iter().map(read).collect();
        return items.map(ExprValue::Array);
    }

    if NUMBER_LITERAL_PATTERN.is_match(trimmed) {
        return Ok(ExprValue::Number(js_number(trimmed)));
    }

    if let Some(value) = ctx.bare_template(trimmed) {
        return Ok(value);
    }

    if ctx.literal_mode.matches(trimmed) {
        let inner = &trimmed[1..trimmed.len() - 1];
        return Ok(ExprValue::String(ctx.unmask(inner, false)));
    }

    if has_grammar_call_prefix(trimmed) {
        return eval_expression_call(trimmed, ctx, validate_only, depth);
    }

    if SAFE_PATH_PATTERN.is_match(trimmed) {
        return Ok(get_by_safe_path(ctx.scope, trimmed));
    }

    Err(ExprError::new(format!(
        "Unsupported expression token: {trimmed}"
    )))
}

fn split_array_items(array: &str) -> Vec<&str> {
    let inner = array[1..array.len() - 1].trim();
    if inner.is_empty() {
        return Vec::new();
    }
    split_top_level(inner, ",")
}

fn parse_primitive_array<F>(array: &str, is_literal: F) -> Result<Vec<ExprValue>, ExprError>
where
    F: Fn(&str) -> bool,
{
    let parts = split_array_items(array).into_iter();
    parts
        .map(|part| read_primitive_array_item(part, &is_literal))
        .collect()
}

fn read_primitive_array_item<F>(token: &str, is_literal: &F) -> Result<ExprValue, ExprError>
where
    F: Fn(&str) -> bool,
{
    let trimmed = strip_outer_parens(token.trim());
    match trimmed {
        "true" => return Ok(ExprValue::Bool(true)),
        "false" => return Ok(ExprValue::Bool(false)),
        "null" => return Ok(ExprValue::Null),
        _ => {}
    }
    if NUMBER_LITERAL_PATTERN.is_match(trimmed) {
        return Ok(ExprValue::Number(js_number(trimmed)));
    }
    if is_literal(trimmed) {
        return Ok(ExprValue::String(trimmed[1..trimmed.len() - 1].to_owned()));
    }
    Err(ExprError::new(format!(
        "Unsupported expression token: {trimmed}"
    )))
}

fn is_quoted(s: &str) -> bool {
    s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
}

fn is_single_literal(quoted: &str) -> bool {
    if !is_quoted(quoted) {
        return false;
    }
    let bytes = quoted.as_bytes();
    let quote = bytes[0];
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if b == quote && !is_escaped(quoted, i) {
            return i == bytes.len() - 1;
        }
    }
    false
}

fn compare_ordered(
    left: &ExprValue,
    right: &ExprValue,
    operator: &str,
    validate_only: bool,
) -> Result<bool, ExprError> {
    if left.is_undefined() || right.is_undefined() {
        let known = if left.is_undefined() { right } else { left };
        if validate_only
            && !known.is_undefined()
            && !matches!(known, ExprValue::Number(_) | ExprValue::String(_))
        {
            return Err(ExprError::new(format!(
                "Ordered comparison {operator} requires two numbers or two strings"
            )));
        }
        return Ok(false);
    }

    let comparison = match (left, right) {
        (ExprValue::Number(l), ExprValue::Number(r)) => {
            if !l.is_finite() || !r.is_finite() {
                if validate_only {
                    return Err(ExprError::new(format!(
                        "Ordered comparison {operator} requires finite numbers"
                    )));
                }
                return Ok(false);
            }
            l - r
        }
        (ExprValue::String(l), ExprValue::String(r)) => f64::from(utf16_compare(l, r)),
        _ => {
            let ln = coerce_ordered_number(left);
            let rn = coerce_ordered_number(right);
            if !ln.is_finite() || !rn.is_finite() {
                if validate_only {
                    return Err(ExprError::new(format!(
                        "Ordered comparison {operator} requires two numbers or two strings"
                    )));
                }
                return Ok(false);
            }
            ln - rn
        }
    };

    Ok(match operator {
        ">" => comparison > 0.0,
        "<" => comparison < 0.0,
        ">=" => comparison >= 0.0,
        _ => comparison <= 0.0,
    })
}

fn coerce_ordered_number(v: &ExprValue) -> f64 {
    match v {
        ExprValue::Number(n) => *n,
        ExprValue::String(s) => js_number(s),
        _ => f64::NAN,
    }
}

fn contains_value(
    left: &ExprValue,
    right: &ExprValue,
    validate_only: bool,
) -> Result<bool, ExprError> {
    if left.is_undefined() || right.is_undefined() {
        return Ok(false);
    }
    if let (ExprValue::String(l), ExprValue::String(r)) = (left, right) {
        return Ok(l.contains(r.as_str()));
    }
    if let ExprValue::Array(items) = left {
        return Ok(items.iter().any(|item| strict_equals(item, right)));
    }
    if validate_only {
        return Err(ExprError::new(
            "contains requires a string or array on the left",
        ));
    }
    Ok(false)
}

fn starts_with_value(
    left: &ExprValue,
    right: &ExprValue,
    validate_only: bool,
) -> Result<bool, ExprError> {
    if left.is_undefined() || right.is_undefined() {
        let known = if left.is_undefined() { right } else { left };
        if validate_only && !known.is_undefined() && !matches!(known, ExprValue::String(_)) {
            return Err(ExprError::new("startsWith requires two strings"));
        }
        return Ok(false);
    }
    if let (ExprValue::String(l), ExprValue::String(r)) = (left, right) {
        return Ok(l.starts_with(r.as_str()));
    }
    if validate_only {
        return Err(ExprError::new("startsWith requires two strings"));
    }
    Ok(false)
}

fn matches_value(
    left: &ExprValue,
    right: &ExprValue,
    validate_only: bool,
) -> Result<bool, ExprError> {
    if validate_only {
        if let ExprValue::String(l) = left
            && l.len() > MAX_GLOB_VALUE_CHARS
        {
            return Err(ExprError::new(format!(
                "matches value exceeds {MAX_GLOB_VALUE_CHARS} characters"
            )));
        }
        if let ExprValue::String(r) = right
            && r.len() > MAX_GLOB_PATTERN_CHARS
        {
            return Err(ExprError::new(format!(
                "matches pattern exceeds {MAX_GLOB_PATTERN_CHARS} characters"
            )));
        }
    }
    if left.is_undefined() || right.is_undefined() {
        let known = if left.is_undefined() { right } else { left };
        if validate_only && !known.is_undefined() && !matches!(known, ExprValue::String(_)) {
            return Err(ExprError::new(
                "matches requires a string value and a glob pattern",
            ));
        }
        return Ok(false);
    }
    match (left, right) {
        (ExprValue::String(l), ExprValue::String(r)) => matches_glob(l, r).map_err(ExprError::new),
        _ => {
            if validate_only {
                return Err(ExprError::new(
                    "matches requires a string value and a glob pattern",
                ));
            }
            Ok(false)
        }
    }
}

fn is_value_in(
    left: &ExprValue,
    right: &ExprValue,
    validate_only: bool,
) -> Result<bool, ExprError> {
    if right.is_undefined() {
        return Ok(false);
    }
    let ExprValue::Array(arr) = right else {
        if validate_only {
            return Err(ExprError::new("in requires an array on the right"));
        }
        return Ok(false);
    };
    if left.is_undefined() {
        return Ok(false);
    }
    Ok(arr.iter().any(|item| strict_equals(item, left)))
}

pub fn matches_glob(value: &str, pattern: &str) -> Result<bool, String> {
    if pattern.len() > MAX_GLOB_PATTERN_CHARS {
        return Err(format!(
            "matches pattern exceeds {MAX_GLOB_PATTERN_CHARS} characters"
        ));
    }
    if value.len() > MAX_GLOB_VALUE_CHARS {
        return Err(format!(
            "matches value exceeds {MAX_GLOB_VALUE_CHARS} characters"
        ));
    }
    let vb = value.as_bytes();
    let pb = pattern.as_bytes();
    let (mut vi, mut pi) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut star_vi = 0usize;
    while vi < vb.len() {
        if pi < pb.len() && pb[pi] == b'*' {
            star_idx = Some(pi);
            pi += 1;
            star_vi = vi;
        } else if pi < pb.len() && (pb[pi] == b'?' || pb[pi] == vb[vi]) {
            pi += 1;
            vi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            star_vi += 1;
            vi = star_vi;
        } else {
            return Ok(false);
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    Ok(pi == pb.len())
}

/* --------------------- Calls: catalog() & coalesce() ---------------------- */

struct ParsedCall<'a> {
    name: &'static str,
    args: Vec<&'a str>,
    suffix: &'a str,
}

fn has_grammar_call_prefix(s: &str) -> bool {
    s.starts_with("catalog(") || s.starts_with("coalesce(")
}

fn parse_call(trimmed: &str) -> Result<ParsedCall<'_>, ExprError> {
    let name: &'static str = if trimmed.starts_with("catalog(") {
        "catalog"
    } else if trimmed.starts_with("coalesce(") {
        "coalesce"
    } else {
        return Err(ExprError::new(format!(
            "Unsupported expression token: {trimmed}"
        )));
    };

    let open_idx = name.len();
    let bytes = trimmed.as_bytes();
    let (mut paren_depth, mut bracket_depth) = (0_i32, 0_i32);
    let mut quote = 0_u8;
    let mut close_idx: Option<usize> = None;
    for (i, &ch) in bytes.iter().enumerate().skip(open_idx) {
        if (ch == b'"' || ch == b'\'') && !is_escaped(trimmed, i) {
            if quote == ch {
                quote = 0;
            } else if quote == 0 {
                quote = ch;
            }
            continue;
        }
        if quote != 0 {
            continue;
        }
        match ch {
            b'(' => paren_depth += 1,
            b')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    if bracket_depth != 0 {
                        return Err(ExprError::syntax(format!(
                            "Unbalanced brackets in {name}() call"
                        )));
                    }
                    close_idx = Some(i);
                    break;
                }
            }
            b'[' => bracket_depth += 1,
            b']' => {
                bracket_depth -= 1;
                if bracket_depth < 0 {
                    return Err(ExprError::syntax(format!(
                        "Unbalanced brackets in {name}() call"
                    )));
                }
            }
            _ => {}
        }
    }
    let Some(close_idx) = close_idx else {
        return Err(ExprError::syntax(format!("Unterminated {name}() call")));
    };
    if quote != 0 || paren_depth != 0 || bracket_depth != 0 {
        return Err(ExprError::syntax(format!("Unterminated {name}() call")));
    }

    let raw_suffix = &trimmed[close_idx + 1..];
    let mut suffix = "";
    if !raw_suffix.is_empty() {
        if name != "catalog" {
            return Err(ExprError::syntax(format!(
                "Unexpected trailing text after {name}(): {raw_suffix}"
            )));
        }
        if !CATALOG_SUFFIX_PATTERN.is_match(raw_suffix) {
            return Err(ExprError::syntax(format!(
                "Invalid catalog() property path: {raw_suffix}"
            )));
        }
        suffix = &raw_suffix[1..];
        if suffix.split('.').any(is_prototype_key) {
            return Err(ExprError::syntax(format!(
                "Invalid catalog() property path: {raw_suffix}"
            )));
        }
    }

    let args_raw = trimmed[open_idx + 1..close_idx].trim();
    let mut args = Vec::new();
    if !args_raw.is_empty() {
        args = split_top_level(args_raw, ",");
        if args.contains(&"") {
            return Err(ExprError::new("Expression value cannot be empty"));
        }
        for &arg in &args {
            let literal = strip_outer_parens(arg);
            if is_quoted(literal) && !is_single_literal(literal) {
                return Err(ExprError::new(format!(
                    "Unsupported expression token: {arg}"
                )));
            }
        }
    }

    match name {
        "catalog" => {
            if args.len() < 2 || args.len() > 3 {
                return Err(ExprError::syntax("catalog() requires 2 or 3 arguments"));
            }
            if args.len() == 3 && !suffix.is_empty() {
                return Err(ExprError::syntax(
                    "catalog() with a path argument cannot also have a dotted suffix",
                ));
            }
        }
        "coalesce" if args.is_empty() => {
            return Err(ExprError::syntax("coalesce() requires at least 1 argument"));
        }
        _ => {}
    }

    Ok(ParsedCall { name, args, suffix })
}

fn is_coalesce_hit(v: &ExprValue) -> bool {
    match v {
        ExprValue::Undefined | ExprValue::Null => false,
        ExprValue::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn validate_catalog_static_args(
    type_val: &ExprValue,
    key_val: &ExprValue,
    path_val: &ExprValue,
) -> Result<(), String> {
    let check = |name: &str,
                 val: &ExprValue,
                 validate: &dyn Fn(&str) -> Result<(), String>|
     -> Result<(), String> {
        if val.is_undefined() {
            return Ok(());
        }
        let ExprValue::String(text) = val else {
            return Err(format!("catalog() {name} must be a string"));
        };
        validate(text).map_err(|e| format!("catalog() {name}: {e}"))
    };
    check("type", type_val, &|slug| {
        validate_catalog_slug("slug", slug)
    })?;
    check("key", key_val, &validate_catalog_key)?;
    check("path", path_val, &validate_catalog_path)?;
    Ok(())
}

fn eval_expression_call(
    trimmed: &str,
    ctx: &EvalCtx<'_>,
    validate_only: bool,
    depth: usize,
) -> Result<ExprValue, ExprError> {
    if depth > MAX_CALL_DEPTH {
        return Err(ExprError::syntax(format!(
            "Expression call nesting exceeds maximum depth {MAX_CALL_DEPTH}"
        )));
    }
    let call = parse_call(trimmed)?;
    match call.name {
        "catalog" => {
            if let Some(ref refused) = ctx.scope.catalog_refused {
                return Err(ExprError::new(refused.clone()));
            }
            let type_val = read_value_depth(call.args[0], ctx, validate_only, depth + 1)?;
            let key_val = read_value_depth(call.args[1], ctx, validate_only, depth + 1)?;
            let has_path_arg = call.args.len() == 3;
            let path_val = if has_path_arg {
                read_value_depth(call.args[2], ctx, validate_only, depth + 1)?
            } else {
                ExprValue::String(call.suffix.to_owned())
            };
            if validate_only {
                validate_catalog_static_args(&type_val, &key_val, &path_val)
                    .map_err(ExprError::new)?;
                return Ok(ExprValue::Undefined);
            }
            let (ExprValue::String(slug), Some(key), ExprValue::String(path)) =
                (type_val, catalog_key(&key_val), path_val)
            else {
                return Ok(ExprValue::Null);
            };
            match ctx.scope.catalog {
                Some(catalog) if !slug.is_empty() => {
                    let found = catalog.lookup((slug, key, path)).map_err(ExprError::new)?;
                    Ok(found.map_or(ExprValue::Null, |value| ExprValue::from_json(&value)))
                }
                _ => Ok(ExprValue::Null),
            }
        }
        "coalesce" => {
            if validate_only {
                for &arg in &call.args {
                    let _ = read_value_depth(arg, ctx, true, depth + 1)?;
                }
                return Ok(ExprValue::Undefined);
            }
            for &arg in &call.args {
                let val = read_value_depth(arg, ctx, false, depth + 1)?;
                if is_coalesce_hit(&val) {
                    return Ok(val);
                }
            }
            Ok(ExprValue::Null)
        }
        _ => Err(ExprError::new(format!(
            "Unsupported expression token: {trimmed}"
        ))),
    }
}

/* --------------------- Template Call Validation --------------------------- */

const ERR_CALL_READS_SECRET: &str = "catalog() and coalesce() arguments cannot read env.* or secret.*; use {{env.NAME}} or {{secret.NAME}} on its own";

/// Checks a call without running it and says whether it reads a deferred root.
fn inspect_template_call(
    expr: &str,
    deferred_roots: &[&str],
    depth: usize,
) -> Result<bool, String> {
    if depth > MAX_CALL_DEPTH {
        return Err(format!(
            "Expression call nesting exceeds maximum depth {MAX_CALL_DEPTH}"
        ));
    }
    let call = parse_call(expr).map_err(|e| e.message)?;
    let mut static_args = Vec::with_capacity(call.args.len().max(3));
    let mut deferred = false;
    for &arg in &call.args {
        let (arg_deferred, value) = inspect_template_arg(arg, deferred_roots, depth + 1)?;
        deferred |= arg_deferred;
        static_args.push(value);
    }
    if call.name == "catalog" {
        if static_args.len() == 2 {
            static_args.push(ExprValue::String(call.suffix.to_owned()));
        }
        validate_catalog_static_args(&static_args[0], &static_args[1], &static_args[2])?;
    }
    Ok(deferred)
}

fn inspect_template_arg(
    token: &str,
    deferred_roots: &[&str],
    depth: usize,
) -> Result<(bool, ExprValue), String> {
    let trimmed = strip_outer_parens(token.trim());
    match trimmed {
        "true" => return Ok((false, ExprValue::Bool(true))),
        "false" => return Ok((false, ExprValue::Bool(false))),
        "null" => return Ok((false, ExprValue::Null)),
        _ => {}
    }
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let items = parse_primitive_array(trimmed, is_quoted).map_err(|e| e.message)?;
        return Ok((false, ExprValue::Array(items)));
    }
    if NUMBER_LITERAL_PATTERN.is_match(trimmed) {
        return Ok((false, ExprValue::Number(js_number(trimmed))));
    }
    if is_quoted(trimmed) {
        return Ok((
            false,
            ExprValue::String(trimmed[1..trimmed.len() - 1].to_owned()),
        ));
    }
    if has_grammar_call_prefix(trimmed) {
        let deferred = inspect_template_call(trimmed, deferred_roots, depth)?;
        return Ok((deferred, ExprValue::Undefined));
    }
    let normalized = PATH_INDEX_PATTERN.replace_all(trimmed, ".$1");
    let root = normalized.split('.').next().unwrap_or("");
    if root == "env" || root == "secret" {
        return Err(ERR_CALL_READS_SECRET.to_owned());
    }
    if !TEMPLATE_PATH_PATTERN.is_match(trimmed) {
        return Err(format!("Unsupported expression token: {trimmed}"));
    }
    if normalized.split('.').any(is_prototype_key) {
        return Err(format!("Unsupported expression token: {trimmed}"));
    }
    Ok((deferred_roots.contains(&root), ExprValue::Undefined))
}

pub fn validate_template_calls(value: &Value) -> Result<(), String> {
    match value {
        Value::String(s) => {
            for m in TEMPLATE_CALL_OPEN.find_iter(s) {
                let rest = &s[m.start()..];
                let Some(caps) = MULTI_REF_PATTERN.captures(rest) else {
                    return Err(
                        "a template call must close with }} and cannot contain }".to_owned()
                    );
                };
                if caps.get(0).is_none_or(|whole| whole.start() != 0) {
                    return Err(
                        "a template call must close with }} and cannot contain }".to_owned()
                    );
                }
                let inner = caps.get(1).map(|c| c.as_str().trim()).unwrap_or("");
                inspect_template_call(inner, &[], 0)?;
            }
            Ok(())
        }
        Value::Array(arr) => {
            for item in arr {
                validate_template_calls(item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for val in map.values() {
                validate_template_calls(val)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/* --------------------- Template Call Evaluation --------------------------- */

pub(crate) enum TemplateCall {
    /// Reads a root that a later pass binds.
    Deferred,
    Unresolved,
    Value(Value),
}

pub(crate) fn is_template_call(expr: &str) -> bool {
    has_grammar_call_prefix(expr)
}

/// Evaluates the `catalog()` or `coalesce()` call of one `{{...}}` template.
pub(crate) fn eval_template_call(
    expr: &str,
    scope: &Value,
    deferred_roots: &[&str],
    catalog: Option<&CatalogAnswers>,
) -> Result<TemplateCall, String> {
    match inspect_template_call(expr, deferred_roots, 0) {
        Ok(true) => Ok(TemplateCall::Deferred),
        Ok(false) => Ok(eval_template_value(expr, scope, catalog, 0)?
            .map_or(TemplateCall::Unresolved, TemplateCall::Value)),
        Err(_) => Ok(TemplateCall::Unresolved),
    }
}

fn eval_template_value(
    token: &str,
    scope: &Value,
    catalog: Option<&CatalogAnswers>,
    depth: usize,
) -> Result<Option<Value>, String> {
    if depth > MAX_CALL_DEPTH {
        return Ok(None);
    }
    let trimmed = strip_outer_parens(token.trim());
    if !has_grammar_call_prefix(trimmed) {
        return Ok(match inspect_template_arg(trimmed, &[], depth) {
            Ok((_, ExprValue::Undefined)) => {
                let path = PATH_INDEX_PATTERN.replace_all(trimmed, ".$1");
                get_by_path(scope, &path).cloned()
            }
            Ok((_, literal)) => literal.into_json(),
            Err(_) => None,
        });
    }
    let Ok(call) = parse_call(trimmed) else {
        return Ok(None);
    };
    if call.name == "coalesce" {
        for &arg in &call.args {
            let value = eval_template_value(arg, scope, catalog, depth + 1)?;
            if value.as_ref().is_some_and(|v| !v.is_null() && v != "") {
                return Ok(value);
            }
        }
        return Ok(None);
    }
    let mut args = Vec::with_capacity(3);
    for &arg in &call.args {
        args.push(eval_template_value(arg, scope, catalog, depth + 1)?.unwrap_or_default());
    }
    let path = match args.get(2) {
        Some(path) => path.as_str(),
        None => Some(call.suffix),
    };
    let (Some(slug), Some(key), Some(path), Some(catalog)) = (
        args[0].as_str().filter(|slug| !slug.is_empty()),
        catalog_key(&ExprValue::from_json(&args[1])),
        path,
        catalog,
    ) else {
        return Ok(None);
    };
    catalog.lookup((slug.to_owned(), key, path.to_owned()))
}

/* --------------------- Parsing / Splitting Helpers ------------------------ */

fn split_comparison<'a>(expression: &'a str, operator: &str) -> Option<(&'a str, &'a str)> {
    let parts = if is_word_comparison_op(operator) {
        split_word_comparison(expression, operator)
    } else {
        split_top_level(expression, operator)
    };
    if parts.len() == 2 {
        Some((parts[0], parts[1]))
    } else {
        None
    }
}

fn split_word_comparison<'a>(expression: &'a str, operator: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let bytes = expression.as_bytes();
    let op_bytes = operator.as_bytes();
    let (mut paren_depth, mut bracket_depth) = (0_i32, 0_i32);
    let mut quote = 0_u8;
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let ch = bytes[i];
        if (ch == b'"' || ch == b'\'') && !is_escaped(expression, i) {
            if quote == ch {
                quote = 0;
            } else if quote == 0 {
                quote = ch;
            }
            i += 1;
            continue;
        }
        if quote != 0 {
            i += 1;
            continue;
        }
        match ch {
            b'(' => paren_depth += 1,
            b')' => paren_depth -= 1,
            b'[' => bracket_depth += 1,
            b']' => bracket_depth -= 1,
            _ => {}
        }
        if paren_depth == 0
            && bracket_depth == 0
            && i > 0
            && i + op_bytes.len() < bytes.len()
            && &bytes[i..i + op_bytes.len()] == op_bytes
            && is_space_byte(bytes[i - 1])
            && is_space_byte(bytes[i + op_bytes.len()])
        {
            parts.push(expression[start..i].trim());
            start = i + op_bytes.len();
            i += op_bytes.len();
            continue;
        }
        i += 1;
    }
    if parts.is_empty() {
        vec![expression.trim()]
    } else {
        parts.push(expression[start..].trim());
        parts
    }
}

fn split_top_level<'a>(expression: &'a str, operator: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let bytes = expression.as_bytes();
    let op_bytes = operator.as_bytes();
    let (mut paren_depth, mut bracket_depth) = (0_i32, 0_i32);
    let mut quote = 0_u8;
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let ch = bytes[i];
        if (ch == b'"' || ch == b'\'') && !is_escaped(expression, i) {
            if quote == ch {
                quote = 0;
            } else if quote == 0 {
                quote = ch;
            }
            i += 1;
            continue;
        }
        if quote != 0 {
            i += 1;
            continue;
        }
        match ch {
            b'(' => paren_depth += 1,
            b')' => paren_depth -= 1,
            b'[' => bracket_depth += 1,
            b']' => bracket_depth -= 1,
            _ => {}
        }
        if paren_depth == 0
            && bracket_depth == 0
            && i + op_bytes.len() <= bytes.len()
            && &bytes[i..i + op_bytes.len()] == op_bytes
        {
            parts.push(expression[start..i].trim());
            start = i + op_bytes.len();
            i += op_bytes.len();
            continue;
        }
        i += 1;
    }
    if parts.is_empty() {
        vec![expression.trim()]
    } else {
        parts.push(expression[start..].trim());
        parts
    }
}

fn is_escaped(value: &str, index: usize) -> bool {
    let bytes = value.as_bytes();
    let mut backslashes = 0usize;
    let mut cursor = index;
    while cursor > 0 && bytes[cursor - 1] == b'\\' {
        backslashes += 1;
        cursor -= 1;
    }
    backslashes % 2 == 1
}

fn is_space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b)
}

fn strip_outer_parens(mut expression: &str) -> &str {
    while expression.starts_with('(')
        && expression.ends_with(')')
        && wraps_whole_expression(expression)
    {
        expression = expression[1..expression.len() - 1].trim();
    }
    expression
}

fn wraps_whole_expression(expression: &str) -> bool {
    let bytes = expression.as_bytes();
    let mut depth = 0_i32;
    let mut quote = 0_u8;
    for (i, &ch) in bytes.iter().enumerate() {
        if (ch == b'"' || ch == b'\'') && !is_escaped(expression, i) {
            if quote == ch {
                quote = 0;
            } else if quote == 0 {
                quote = ch;
            }
            continue;
        }
        if quote != 0 {
            continue;
        }
        if ch == b'(' {
            depth += 1;
        } else if ch == b')' {
            depth -= 1;
        }
        if depth == 0 && i < bytes.len() - 1 {
            return false;
        }
    }
    depth == 0
}

fn get_by_safe_path(scope: &Scope<'_>, path: &str) -> ExprValue {
    let normalized = PATH_INDEX_PATTERN.replace_all(path, ".$1");
    let mut segments = normalized.split('.');
    let Some(root) = segments.next() else {
        return ExprValue::Undefined;
    };
    let mut current: &Value = match root {
        "context" => &scope.context,
        "inputs" => &scope.inputs,
        _ => return ExprValue::Undefined,
    };
    for seg in segments {
        match current {
            Value::Object(map) => {
                let Some(next) = map.get(seg) else {
                    return ExprValue::Undefined;
                };
                current = next;
            }
            Value::Array(arr) => {
                let Some(idx) = parse_index(seg) else {
                    return ExprValue::Undefined;
                };
                let Some(next) = arr.get(idx) else {
                    return ExprValue::Undefined;
                };
                current = next;
            }
            _ => return ExprValue::Undefined,
        }
    }
    ExprValue::from_json(current)
}

pub fn get_by_path<'a>(source: &'a Value, path: &str) -> Option<&'a Value> {
    let normalized = PATH_INDEX_PATTERN.replace_all(path, ".$1");
    let mut current = source;
    for seg in normalized.split('.') {
        if is_prototype_key(seg) {
            return None;
        }
        match current {
            Value::Object(map) => {
                current = map.get(seg)?;
            }
            Value::Array(arr) => {
                let idx = parse_index(seg)?;
                current = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn parse_index(key: &str) -> Option<usize> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = key.parse::<usize>().ok()?;
    (n <= (1 << 30)).then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_and_evaluates_core_expression_grammar() {
        assert!(
            validate_expression(r#"context.step.output.ok === true && context.input.count >= 2"#)
                .valid
        );
        assert!(validate_expression(r#"context.input.tier in ["p0", "p1"]"#).valid);
        assert!(validate_expression(r#"catalog("service", context.input.s).tier === "a""#).valid);
        let bad = validate_expression(r#"context.input.a === 1 and context.input.b === 2"#);
        assert!(!bad.valid);
        assert!(bad.message.contains("&&"));

        let scope = Scope {
            context: json!({
                "input": { "tier": "p0", "count": 3, "name": "orders-api" },
                "step": { "output": { "ok": true } }
            }),
            inputs: json!({}),
            ..Scope::default()
        };
        assert!(
            evaluate_expression(
                r#"context.step.output.ok === true && context.input.tier in ["p0", "p1"] && context.input.name matches "orders-*""#,
                &scope
            )
            .unwrap()
        );
    }

    #[test]
    fn validates_template_calls_and_sensitive_keys() {
        assert!(
            validate_template_calls(
                &json!({"ch": "{{catalog(\"service\", context.input.s, \"owner.channel\")}}"})
            )
            .is_ok()
        );
        assert!(
            validate_template_calls(&json!({"bad": "{{catalog(\"BadSlug\", \"k\")}}"})).is_err()
        );
        assert!(
            validate_template_calls(&json!({"sec": "{{coalesce(secret.API_KEY, \"x\")}}"}))
                .is_err()
        );
        assert!(is_sensitive_key("apiKey"));
        assert!(is_sensitive_key("passwordHash"));
        assert!(!is_sensitive_key("tokens"));
        assert_eq!(
            whole_template_reference(" {{ context.a.output }} "),
            Some("context.a.output")
        );
        assert_eq!(whole_template_reference("hi {{context.a.output}}"), None);
    }
}
