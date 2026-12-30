use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Number, Value};
use url::Url;

pub const TOOL_APPROVAL_POLICY_KEY: &str = "tools.approvalRequired";
pub const APPROVALS_REQUIRE_SECOND_PERSON_KEY: &str = "approvals.requireSecondPerson";
pub const AGENTS_REQUIRE_SECOND_PERSON_KEY: &str = "agents.publishRequiresSecondPerson";
pub const RETENTION_ARCHIVE_RUN_EVENTS_KEY: &str = "retention.archiveRunEvents";

pub const MAX_MODEL_ID_BYTES: usize = 128;
pub const GUIDANCE_SCOPE_MAX_BYTES: usize = 8 * 1024;

const DEFAULT_HTTP_TIMEOUT_MS: f64 = 30_000.0;
const MAX_HTTP_TIMEOUT_MS: f64 = 600_000.0;
const DEFAULT_HTTP_MAX_RESPONSE_BYTES: f64 = 1_000_000.0;
const MAX_HTTP_MAX_RESPONSE_BYTES: f64 = (64 * 1_048_576) as f64;
const DEFAULT_HTTP_MAX_REDIRECTS: f64 = 5.0;
const MAX_HTTP_MAX_REDIRECTS: f64 = 20.0;
const DEFAULT_HTTP_STREAM_PREVIEW: f64 = 65_536.0;
const MIN_HTTP_STREAM_PREVIEW: f64 = 1_024.0;
const MAX_HTTP_STREAM_PREVIEW: f64 = 1_048_576.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    String,
    Number,
    Boolean,
}

impl ValueType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum DefaultVal {
    Str(&'static str),
    Num(f64),
    Bool(bool),
}

impl DefaultVal {
    pub fn to_json(self) -> Value {
        match self {
            Self::Str(s) => Value::String(s.to_owned()),
            Self::Num(n) => json_number(n),
            Self::Bool(b) => Value::Bool(b),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum CustomValidator {
    None,
    AnthropicModelId,
    AiOperatorGuidance,
    CloudflareAccountId,
    ToolApprovalPolicy,
    MemoryAllowedKinds,
    MemoryRetentionDaysByKind,
    MemoryEmbeddingModel,
    MemoryEmbeddingBaseUrl,
    RecoverySlaPolicies,
    MemoryEntriesDays,
}

#[derive(Debug, Clone, Copy)]
pub struct Definition {
    pub key: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub value_type: ValueType,
    pub default: DefaultVal,
    pub env_keys: &'static [&'static str],
    pub allowed_values: &'static [&'static str],
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub allow_empty: bool,
    pub fractional: bool,
    pub reject_fractional: bool,
    pub validator: CustomValidator,
}

#[derive(Debug, Clone)]
pub struct ResolvedEntry {
    pub def: &'static Definition,
    pub value: Value,
    pub source: &'static str,
}

pub const MEMORY_KINDS: &[&str] = &[
    "recovery_rationale",
    "run_summary",
    "runbook_fragment",
    "patch_rationale",
    "generated_workflow",
    "workflow_vector",
    "agent_episode",
];

/// Exact 36 built-in tool names registered in Go's `executors.SharedToolRegistry()`.
pub const BUILTIN_TOOL_NAMES: &[&str] = &[
    "catalog.lookup",
    "csv.fetch",
    "csv.filter",
    "csv.parse",
    "csv.stringify",
    "db.query.read",
    "db.query.transaction",
    "db.query.write",
    "db.schema.describe",
    "email.send",
    "github.add_labels",
    "github.create_comment",
    "github.create_issue",
    "github.get_pull_request",
    "github.list_commits",
    "github.list_issues",
    "github.list_pull_requests",
    "http.request",
    "json.merge",
    "json.parse",
    "json.pick",
    "json.set",
    "pagerduty.incident.acknowledge",
    "pagerduty.incident.get",
    "pagerduty.incident.snooze",
    "pagerduty.outcome.verify",
    "pagerduty.policy.evaluate",
    "pdf.generate",
    "sheet.append",
    "slack.post",
    "text.uppercase",
    "time.now",
    "time.window",
    "vector.search",
    "vector.upsert",
    "webhook.send",
];

pub fn is_builtin_tool(name: &str) -> bool {
    BUILTIN_TOOL_NAMES.binary_search(&name).is_ok()
}

pub fn parse_tool_approval_policy(text: &str) -> Result<HashSet<String>, String> {
    let mut names = HashSet::new();
    for entry in text.split(',') {
        let name = entry.trim();
        if name.is_empty() {
            continue;
        }
        if name.len() > 80 || !TOOL_NAME_PATTERN.is_match(name) {
            return Err(format!(
                "{TOOL_APPROVAL_POLICY_KEY} entry {name:?} is not a tool name"
            ));
        }
        names.insert(name.to_owned());
    }
    if names.len() > 64 {
        return Err(format!(
            "{TOOL_APPROVAL_POLICY_KEY} lists more than 64 tools"
        ));
    }
    Ok(names)
}

fn max_memory_retention_days(kind: &str) -> Option<i64> {
    match kind {
        "recovery_rationale" => Some(730),
        "run_summary" => Some(365),
        "runbook_fragment" => Some(36_500),
        "patch_rationale" => Some(730),
        "generated_workflow" => Some(730),
        "workflow_vector" => Some(730),
        "agent_episode" => Some(730),
        _ => None,
    }
}

static FORBIDDEN_VALUE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(sk-|sk-ant-|xox[baprs]-|ghp_|github_pat_|ya29\.|AKIA|Bearer\s+)|^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.|-----BEGIN [A-Z ]+PRIVATE KEY-----|postgres(?:ql)?://|redis://")
        .expect("valid forbidden value regex")
});

static ANTHROPIC_MODEL_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").expect("valid model regex"));

static EMBEDDING_MODEL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/-]*$").expect("valid embedding model regex")
});

static TOOL_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z][a-z0-9_]*(\.[a-z0-9_]+)*$").expect("valid tool name regex")
});

static CLOUDFLARE_ACCOUNT_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-fA-F0-9]{32}$").expect("valid cf account regex"));

static PRICE_OVERRIDE_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Z0-9]+").expect("valid price override regex"));

struct SecretShape {
    pattern: Regex,
    has_trailing: bool,
}

static SECRET_SHAPES: LazyLock<Vec<SecretShape>> = LazyLock::new(|| {
    vec![
        SecretShape {
            pattern: Regex::new(
                r"(^|[^A-Za-z0-9_])(sk-(?:(?:ant|proj)-)?[A-Za-z0-9_-]{20,})($|[^A-Za-z0-9_-])",
            )
            .unwrap(),
            has_trailing: true,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(ghp_[A-Za-z0-9]{20,})").unwrap(),
            has_trailing: false,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(github_pat_[A-Za-z0-9_]{20,})").unwrap(),
            has_trailing: false,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(gh[ousr]_[A-Za-z0-9]{20,})").unwrap(),
            has_trailing: false,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(xox[baprs]-[A-Za-z0-9-]{10,})").unwrap(),
            has_trailing: false,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(jly_agent_[A-Za-z0-9_-]{20,})").unwrap(),
            has_trailing: false,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(AKIA[0-9A-Z]{16})($|[^A-Za-z0-9])").unwrap(),
            has_trailing: true,
        },
        SecretShape {
            pattern: Regex::new(r"(^|[^A-Za-z0-9])(AIza[A-Za-z0-9_-]{35})($|[^A-Za-z0-9])")
                .unwrap(),
            has_trailing: true,
        },
        SecretShape {
            pattern: Regex::new(r"(?i)(^|[^A-Za-z0-9])(Bearer\s+[A-Za-z0-9_\-.]{16,})").unwrap(),
            has_trailing: false,
        },
        SecretShape {
            pattern: Regex::new(
                r"(^|[^A-Za-z0-9])(eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,})",
            )
            .unwrap(),
            has_trailing: false,
        },
    ]
});

static GUIDANCE_SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)sk-(?:(?:ant|proj)-)?[A-Za-z0-9_-]{20,}").unwrap(),
        Regex::new(r"(?i)ya29\.[A-Za-z0-9._-]{20,}").unwrap(),
        Regex::new(r#"(?i)(?:postgres(?:ql)?|mysql|mariadb|redis(?:s)?)://[^\s"'<>]+"#).unwrap(),
        Regex::new(r#"(?i)https?://[^\s:/@"'<>]+:[^@\s/"'<>]+@[^\s"'<>]+"#).unwrap(),
        Regex::new(
            r"(?is)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
        )
        .unwrap(),
    ]
});

/// Matches Go's `encoding/json` number formatting: integer-valued floats omit `.0`.
pub fn json_number(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v >= (i64::MIN as f64) && v <= (i64::MAX as f64) {
        return Value::Number(Number::from(v as i64));
    }
    Number::from_f64(v)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn trim_float(v: f64) -> String {
    if v == (v as i64) as f64 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.6}");
    s.trim_end_matches('0').to_owned()
}

pub fn matches_forbidden_value(s: &str) -> bool {
    FORBIDDEN_VALUE_PATTERN.is_match(s)
}

pub fn scrub_secret_shapes(input: &str) -> String {
    let mut output = input.to_owned();
    for shape in SECRET_SHAPES.iter() {
        if shape.has_trailing {
            output = shape
                .pattern
                .replace_all(&output, "${1}[redacted]${3}")
                .into_owned();
        } else {
            output = shape
                .pattern
                .replace_all(&output, "${1}[redacted]")
                .into_owned();
        }
    }
    output
}

pub fn contains_guidance_secret(value: &str) -> bool {
    let mut scrubbed = scrub_secret_shapes(value);
    for pat in GUIDANCE_SECRET_PATTERNS.iter() {
        scrubbed = pat.replace_all(&scrubbed, "[redacted]").into_owned();
    }
    scrubbed != value
}

pub fn normalize_model_id(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= MAX_MODEL_ID_BYTES
        && ANTHROPIC_MODEL_ID_PATTERN.is_match(trimmed)
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

pub fn price_override_env_key(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.len() > MAX_MODEL_ID_BYTES {
        return String::new();
    }
    let Some(normalized) = normalize_model_id(&trimmed.to_ascii_lowercase()) else {
        return String::new();
    };
    let upper = normalized.to_ascii_uppercase();
    format!(
        "JANUSLY_LLM_PRICE_{}",
        PRICE_OVERRIDE_KEY_PATTERN.replace_all(&upper, "_")
    )
}

#[derive(Debug, Clone, Copy)]
pub struct ModelPriceTier {
    pub threshold_tokens: i64,
    pub input_usd_per_1m: f64,
    pub output_usd_per_1m: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct ResolvedModelPrice {
    pub input_usd_per_1m: f64,
    pub output_usd_per_1m: f64,
    pub long_context: Option<ModelPriceTier>,
}

#[derive(Clone, Copy)]
struct StaticModelPrice {
    input: f64,
    output: f64,
    cache_write: f64,
    cache_read: f64,
    long_context: Option<ModelPriceTier>,
}

fn cache_read_multiplier(model: &str) -> f64 {
    let normalized = model.trim().to_ascii_lowercase();
    for (prefix, mult) in [
        ("claude-fable-5-1", 0.025),
        ("claude-mythos-5-1", 0.025),
        ("claude-fable-5-2", 0.025),
        ("claude-mythos-5-2", 0.025),
        ("claude-opus-5-5", 0.05),
        ("claude-sonnet-5-5", 0.05),
    ] {
        if normalized == prefix || normalized.starts_with(&format!("{prefix}-")) {
            return mult;
        }
    }
    0.1
}

fn static_model_price(model: &str) -> Option<StaticModelPrice> {
    let (input, output, long_context) = match model {
        "claude-haiku-4-5-20251001" | "claude-haiku-4-5" => (1.0, 5.0, None),
        "claude-haiku-5-5" => (
            0.10,
            0.50,
            Some(ModelPriceTier {
                threshold_tokens: 100_000,
                input_usd_per_1m: 0.50,
                output_usd_per_1m: 2.50,
            }),
        ),
        "claude-sonnet-4-5-20250929" | "claude-sonnet-4-5" | "claude-sonnet-4-6" => {
            (3.0, 15.0, None)
        }
        "claude-sonnet-5" | "claude-sonnet-5-5" => (2.0, 10.0, None),
        "claude-opus-4-5-20251101"
        | "claude-opus-4-5"
        | "claude-opus-4-6"
        | "claude-opus-4-7"
        | "claude-opus-4-8"
        | "claude-opus-5" => (5.0, 25.0, None),
        "claude-opus-5-5" => (4.0, 20.0, None),
        "claude-fable-5" | "claude-fable-5-1" | "claude-mythos-5-1" => (10.0, 50.0, None),
        "claude-fable-5-2" | "claude-mythos-5-2" => (8.0, 40.0, None),
        _ => return None,
    };
    Some(StaticModelPrice {
        input,
        output,
        cache_write: input * 1.25,
        cache_read: input * cache_read_multiplier(model),
        long_context,
    })
}

fn parse_rate_quad(raw: &str, static_price: Option<StaticModelPrice>) -> Option<(f64, f64)> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 2 && parts.len() != 4 {
        return None;
    }
    let mut rates = Vec::with_capacity(parts.len());
    for part in parts {
        let v = part.trim().parse::<f64>().ok()?;
        if !v.is_finite() || v <= 0.0 {
            return None;
        }
        rates.push(v);
    }
    if rates.len() == 4 {
        return Some((rates[0], rates[1]));
    }
    let sp = static_price?;
    if sp.input <= 0.0 {
        return None;
    }
    let cw = rates[0] * (sp.cache_write / sp.input);
    let cr = rates[0] * (sp.cache_read / sp.input);
    if cw.is_finite() && cw > 0.0 && cr.is_finite() && cr > 0.0 {
        Some((rates[0], rates[1]))
    } else {
        None
    }
}

fn parse_model_price_override(
    raw: &str,
    static_price: Option<StaticModelPrice>,
) -> Option<ResolvedModelPrice> {
    let (base_raw, tier_opt) = match raw.split_once('@') {
        Some((b, t)) => {
            if t.contains('@') {
                return None;
            }
            (b, Some(t))
        }
        None => (raw, None),
    };
    let (input, output) = parse_rate_quad(base_raw, static_price)?;
    let Some(tier_raw) = tier_opt else {
        return Some(ResolvedModelPrice {
            input_usd_per_1m: input,
            output_usd_per_1m: output,
            long_context: None,
        });
    };
    let (threshold_raw, long_rates_raw) = tier_raw.split_once(':')?;
    if long_rates_raw.contains(':') {
        return None;
    }
    let trimmed_threshold = threshold_raw.trim();
    if trimmed_threshold.starts_with('+') {
        return None;
    }
    let threshold = trimmed_threshold.parse::<i64>().ok()?;
    if threshold <= 0 {
        return None;
    }
    let (long_in, long_out) = parse_rate_quad(long_rates_raw, static_price)?;
    Some(ResolvedModelPrice {
        input_usd_per_1m: input,
        output_usd_per_1m: output,
        long_context: Some(ModelPriceTier {
            threshold_tokens: threshold,
            input_usd_per_1m: long_in,
            output_usd_per_1m: long_out,
        }),
    })
}

pub fn resolve_model_price<F: Fn(&str) -> Option<String>>(
    model: &str,
    lookup_env: &F,
) -> Option<ResolvedModelPrice> {
    let trimmed = model.trim();
    if trimmed.len() > MAX_MODEL_ID_BYTES {
        return None;
    }
    let normalized = normalize_model_id(&trimmed.to_ascii_lowercase())?;
    let override_key = price_override_env_key(&normalized);
    let sp = static_model_price(&normalized);
    if let Some(raw) = lookup_env(&override_key)
        && !raw.is_empty()
        && let Some(price) = parse_model_price_override(&raw, sp)
    {
        return Some(price);
    }
    sp.map(|p| ResolvedModelPrice {
        input_usd_per_1m: p.input,
        output_usd_per_1m: p.output,
        long_context: p.long_context,
    })
}

fn has_model_price<F: Fn(&str) -> Option<String>>(model: &str, lookup_env: &F) -> bool {
    resolve_model_price(model, lookup_env).is_some()
}

fn simulator_endpoint_state<F: Fn(&str) -> Option<String>>(lookup_env: &F) -> (bool, bool) {
    let local_stack = lookup_env("JANUSLY_LOCAL_STACK").as_deref() == Some("true");
    let sim_enabled = lookup_env("JANUSLY_LOCAL_INTEGRATION_SIMULATOR").as_deref() == Some("true");
    let providers = lookup_env("JANUSLY_LLM_SIMULATED_PROVIDERS").unwrap_or_default();
    let anthropic_sim = providers.split(',').any(|p| p.trim() == "anthropic");
    let requested = local_stack && sim_enabled && anthropic_sim;
    if !requested {
        return (false, false);
    }
    let base_url = lookup_env("JANUSLY_LLM_SIMULATOR_BASE_URL").unwrap_or_default();
    let trimmed = base_url.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return (true, false);
    };
    if (parsed.scheme() != "http" && parsed.scheme() != "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return (true, false);
    }
    let Some(host) = parsed.host_str() else {
        return (true, false);
    };
    let lower = host.to_ascii_lowercase();
    let valid = !(lower == "anthropic.com" || lower.ends_with(".anthropic.com"));
    (true, valid)
}

fn simulator_valid<F: Fn(&str) -> Option<String>>(lookup_env: &F) -> bool {
    let (requested, valid) = simulator_endpoint_state(lookup_env);
    requested && valid
}

pub fn ai_provider_configured<F: Fn(&str) -> Option<String>>(lookup_env: &F) -> bool {
    let (requested, valid) = simulator_endpoint_state(lookup_env);
    if requested {
        return valid;
    }
    lookup_env("ANTHROPIC_API_KEY").is_some_and(|k| !k.is_empty())
}

pub fn validate_model_for_save<F: Fn(&str) -> Option<String>>(
    model: &str,
    lookup_env: &F,
) -> Result<(), String> {
    if simulator_valid(lookup_env) || has_model_price(model, lookup_env) {
        return Ok(());
    }
    Err(format!(
        "ai.anthropic.model {:?} has no complete configured price; choose a priced model or set {}=<input>,<output>,<cache-write-5m>,<cache-read>",
        model,
        price_override_env_key(model)
    ))
}

pub fn objectstore_configured<F: Fn(&str) -> Option<String>>(lookup_env: &F) -> bool {
    let provider = lookup_env("JANUSLY_OBJECT_STORE_PROVIDER")
        .unwrap_or_default()
        .to_ascii_lowercase();
    match provider.as_str() {
        "local" => !lookup_env("JANUSLY_OBJECT_STORE_LOCAL_DIR")
            .unwrap_or_default()
            .is_empty(),
        "s3" => {
            let bucket = lookup_env("JANUSLY_OBJECT_STORE_BUCKET").unwrap_or_default();
            let ak = lookup_env("AWS_ACCESS_KEY_ID").unwrap_or_default();
            let sk = lookup_env("AWS_SECRET_ACCESS_KEY").unwrap_or_default();
            !bucket.is_empty() && !ak.is_empty() && !sk.is_empty()
        }
        _ => false,
    }
}

pub const DEFINITIONS: &[Definition] = &[
    Definition {
        key: "ai.generationCandidates",
        category: "ai",
        description: "Best-of-N for AI workflow authoring: how many candidate workflows are sampled sequentially per request, rechecking the tenant budget before every provider call and keeping the best by a deterministic readiness score (no LLM judge). 1 (default) samples once; 2–5 trade additional bounded generation calls for lower per-prompt variance.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(1.0),
        env_keys: &["JANUSLY_AI_GENERATION_CANDIDATES"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(5.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.anthropic.model",
        category: "ai",
        description: "Default Anthropic model for this tenant. Saving requires a price: the static catalog or a complete JANUSLY_LLM_PRICE_<MODEL> override.",
        value_type: ValueType::String,
        default: DefaultVal::Str("claude-haiku-5-5"),
        env_keys: &["ANTHROPIC_MODEL"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::AnthropicModelId,
    },
    Definition {
        key: "ai.operatorGuidance",
        category: "ai",
        description: "Bounded Janusly operator guidance for AI generation and recovery. Preferences only: cannot override security, workflow contracts, or system policy. Do not store secrets.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::AiOperatorGuidance,
    },
    Definition {
        key: "ai.authoringExperienceEnabled",
        category: "ai",
        description: "Opt in to explicitly registered saved-version examples for review-only authoring. Requires the process experience gate and workflow_vector memory consent. No env fallback, automatic registration or execution authority.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.agentWriteConsent",
        category: "ai",
        description: "Allow agent and multi-agent planners to invoke write-capable tools only when the workflow also opts in, the process gate is enabled, and human approval dominates every path into the node. No env fallback by design; each tenant must opt in explicitly through the admin API.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.timeoutMs",
        category: "ai",
        description: "LLM request timeout in milliseconds.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(30000.0),
        env_keys: &["JANUSLY_LLM_TIMEOUT_MS"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(600000.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.maxRetries",
        category: "ai",
        description: "AI SDK retry count for LLM calls.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(2.0),
        env_keys: &["JANUSLY_LLM_MAX_RETRIES"],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(10.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.maxOutputUnits",
        category: "ai",
        description: "Maximum output tokens allowed for one LLM provider call. Bounds spend and oversized replies without changing the provider-specific prompt contract.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(4096.0),
        env_keys: &["JANUSLY_LLM_MAX_OUTPUT_UNITS"],
        allowed_values: &[],
        min: Some(256.0),
        max: Some(16384.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.promptMaxChars",
        category: "ai",
        description: "Maximum operator prompt length accepted by AI surfaces. Runtime context has an independent 64 KiB structured-data cap.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(4000.0),
        env_keys: &["AI_PROMPT_MAX_CHARS"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(65536.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.rateLimitPerMin",
        category: "ai",
        description: "Per-org AI operation limit per minute, shared by API surfaces and workflow executor provider calls.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(30.0),
        env_keys: &["AI_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(10000.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.budgetMonthlyUsd",
        category: "ai",
        description: "Monthly recorded-spend threshold for the pre-call AI budget guard. New calls are warned/blocked after completed usage reaches it; concurrent or in-flight calls can finish above it because this is not a prepaid reservation. 0 disables the gate.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(0.0),
        env_keys: &["JANUSLY_AI_BUDGET_MONTHLY_USD"],
        allowed_values: &[],
        min: Some(0.0),
        max: None,
        allow_empty: false,
        fractional: true,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.budgetWarnPercent",
        category: "ai",
        description: "Percent of the monthly budget at which the operator gets a billing.budget.warned audit row + Recovery Center banner.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(80.0),
        env_keys: &["JANUSLY_AI_BUDGET_WARN_PERCENT"],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(100.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.budgetExceededPolicy",
        category: "ai",
        description: "What happens when the monthly budget is exceeded. 'warn' proceeds + audits + toasts; 'block' returns HTTP 402 / mode=fallback.",
        value_type: ValueType::String,
        default: DefaultVal::Str("warn"),
        env_keys: &["JANUSLY_AI_BUDGET_EXCEEDED_POLICY"],
        allowed_values: &["warn", "block"],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "ai.confidenceCalibrationEnabled",
        category: "ai",
        description: "Tenant switch for calibrating AI patch-suggestion confidence against observed accept/reject history. Defaults to true: a daily sweep fits a per-approach linear curve from recovery feedback and the recovery dialog shows the calibrated value as primary. Set false to show the model's raw self-rated confidence unchanged (no curve fit, no calibrated number).",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(true),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "http.timeoutMs",
        category: "http",
        description: "Default outbound HTTP timeout budget in milliseconds.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(DEFAULT_HTTP_TIMEOUT_MS),
        env_keys: &["JANUSLY_HTTP_TIMEOUT_MS"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(MAX_HTTP_TIMEOUT_MS),
        allow_empty: false,
        fractional: false,
        reject_fractional: true,
        validator: CustomValidator::None,
    },
    Definition {
        key: "http.maxResponseBytes",
        category: "http",
        description: "Default maximum decoded body size for HTTP nodes and http.request.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(DEFAULT_HTTP_MAX_RESPONSE_BYTES),
        env_keys: &["JANUSLY_HTTP_MAX_RESPONSE_BYTES"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(MAX_HTTP_MAX_RESPONSE_BYTES),
        allow_empty: false,
        fractional: false,
        reject_fractional: true,
        validator: CustomValidator::None,
    },
    Definition {
        key: "http.maxRedirects",
        category: "http",
        description: "Default maximum redirect hops for outbound HTTP.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(DEFAULT_HTTP_MAX_REDIRECTS),
        env_keys: &["JANUSLY_HTTP_MAX_REDIRECTS"],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(MAX_HTTP_MAX_REDIRECTS),
        allow_empty: false,
        fractional: false,
        reject_fractional: true,
        validator: CustomValidator::None,
    },
    Definition {
        key: "http.streamPreviewBytes",
        category: "http",
        description: "How many bytes of a streamed HTTP response body get captured into the persisted node output for audit when `bodyMode: \"stream\"` is set on an `http` node or `http.request` tool. The full response still flows through the byte cap (`http.maxResponseBytes`); only the preview is what survives into `run_nodes.state_json`. Range 1024..1048576 (1 KB..1 MB), default 65536 (64 KB).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(DEFAULT_HTTP_STREAM_PREVIEW),
        env_keys: &["JANUSLY_HTTP_STREAM_PREVIEW_BYTES"],
        allowed_values: &[],
        min: Some(MIN_HTTP_STREAM_PREVIEW),
        max: Some(MAX_HTTP_STREAM_PREVIEW),
        allow_empty: false,
        fractional: false,
        reject_fractional: true,
        validator: CustomValidator::None,
    },
    Definition {
        key: "email.provider",
        category: "email",
        description: "Default mailer provider for this tenant. Credentials are stored per-org in the encrypted credential vault (email.credential or step credential), with optional operator env fallback.",
        value_type: ValueType::String,
        default: DefaultVal::Str("noop"),
        env_keys: &["JANUSLY_MAILER_PROVIDER"],
        allowed_values: &["resend", "sendgrid", "cloudflare", "simulator", "noop"],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "email.from",
        category: "email",
        description: "Default sender address for email.send when the workflow input omits from.",
        value_type: ValueType::String,
        default: DefaultVal::Str("onboarding@resend.dev"),
        env_keys: &["JANUSLY_MAILER_FROM"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "email.credential",
        category: "email",
        description: "Default vault credential name for email.send (kind resend_api_key, sendgrid_api_key, or cloudflare_email_token) when the workflow step omits credential.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "email.cloudflareAccountId",
        category: "email",
        description: "32-character hexadecimal Cloudflare account ID for Cloudflare Email Sending when email.provider is cloudflare.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &["JANUSLY_CLOUDFLARE_ACCOUNT_ID"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::CloudflareAccountId,
    },
    Definition {
        key: "email.rateLimitPerMin",
        category: "email",
        description: "Per-org email.send limit per minute.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(100.0),
        env_keys: &["JANUSLY_EMAIL_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "digest.weeklyEnabled",
        category: "email",
        description: "Send a weekly operations digest (run totals and open failures over the last 7 days) to this organization's admins through the configured mailer. Off by default; with the noop mailer nothing is sent.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "runs.requireSavedWorkflow",
        category: "runs",
        description: "Require runs to start from a saved workflow instead of an ad-hoc payload.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &["JANUSLY_REQUIRE_SAVED_WORKFLOW"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "subworkflow.maxDepth",
        category: "runs",
        description: "Maximum nested subworkflow depth.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(5.0),
        env_keys: &["JANUSLY_MAX_SUBWORKFLOW_DEPTH"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "runs.streamMaxSubscriptions",
        category: "runs",
        description: "Maximum concurrent live-run SSE subscriptions per organization (per API replica).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(50.0),
        env_keys: &["JANUSLY_STREAM_MAX_SUBSCRIPTIONS"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(1000.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "runs.circuitBreakerThreshold",
        category: "runs",
        description: "Consecutive failed ordinary runs that pause a workflow via its circuit breaker. Range 2..100, default 5 (a threshold of 1 would be a hair trigger). A per-workflow `config.recovery.circuitBreaker.consecutiveFailures` overrides this; setting that to `false` opts a workflow out entirely.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(5.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(2.0),
        max: Some(100.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "runs.humanFormResumeTtlSeconds",
        category: "runs",
        description: "Lifetime of newly-issued human-form resume tokens, in seconds. Range 300..604800 (5 minutes..7 days), default 604800. Each token carries its signed expiry, so changing this affects only tokens issued afterwards.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(604800.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(300.0),
        max: Some(604800.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.writeConsent",
        category: "mcp",
        description: "Allow MCP write tools (workflows.save, etc.) to mutate this organization. Process-wide JANUSLY_MCP_WRITES_ENABLED must also be true. NO env fallback by design \u{2014} each tenant must opt in explicitly via the admin API.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: AGENTS_REQUIRE_SECOND_PERSON_KEY,
        category: "mcp",
        description: "Require someone other than an agent client's creator to approve its publish requests. NO env fallback: each tenant opts in through the admin API.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.clientWriteConsent",
        category: "mcp",
        description: "Allow Janusly's `mcp_tool` workflow steps to invoke write-side tools on external MCP servers. Process-wide JANUSLY_MCP_CLIENT_WRITES_ENABLED must also be true. NO env fallback by design \u{2014} each tenant must opt in explicitly via the admin API.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.clientRateLimitPerMin",
        category: "mcp",
        description: "Per-org rate limit for external `mcp_tool` invocations (per minute, applied as `mcp_client.<alias>.<toolName>` bucket).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(60.0),
        env_keys: &["JANUSLY_MCP_CLIENT_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.clientCommandAllowlist",
        category: "mcp",
        description: "Comma-separated list of executable commands that stdio MCP connections in this org may spawn (e.g. \"node,uvx,npx\"). An explicit empty tenant value denies all stdio commands, even when JANUSLY_MCP_ALLOWED_COMMANDS is set. Only an absent or invalid tenant value falls back to that process environment setting.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &["JANUSLY_MCP_ALLOWED_COMMANDS"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.stdioMaxLifetimeMs",
        category: "mcp",
        description: "Max wall-clock lifetime in milliseconds for a stdio MCP child process. The sandbox layer kills the child (SIGTERM then SIGKILL after a short grace) past this. Range 60000..3600000 (1 min..1 h).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(600000.0),
        env_keys: &["JANUSLY_MCP_STDIO_MAX_LIFETIME_MS"],
        allowed_values: &[],
        min: Some(60000.0),
        max: Some(3600000.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.stdioMaxStderrBytes",
        category: "mcp",
        description: "Max bytes of stderr the sandbox captures from a stdio MCP child before killing it. Captured stderr is secret-shape redacted before logging. Range 1024..1048576 (1 KiB..1 MiB).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(65536.0),
        env_keys: &["JANUSLY_MCP_STDIO_MAX_STDERR_BYTES"],
        allowed_values: &[],
        min: Some(1024.0),
        max: Some(1048576.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "mcp.stdioMaxVmKb",
        category: "mcp",
        description: "Reserved virtual-memory cap (KB) for stdio MCP children. NOT enforced by the current runtime: the production image is distroless and carries no prlimit, and the runtime does not set a child rlimit without one. The active sandbox bounds are the command allowlist, env whitelist, bounded lifetime, and capped stderr; the container's own memory limit bounds the process tree. Kept for forward compatibility. Range 131072..4194304 (128 MiB..4 GiB).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(524288.0),
        env_keys: &["JANUSLY_MCP_STDIO_MAX_VM_KB"],
        allowed_values: &[],
        min: Some(131072.0),
        max: Some(4194304.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "slack.rateLimitPerMin",
        category: "integrations",
        description: "Per-org slack.post tool calls per minute.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(60.0),
        env_keys: &["JANUSLY_SLACK_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "github.rateLimitPerMin",
        category: "integrations",
        description: "Per-org github.* tool calls per minute.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(60.0),
        env_keys: &["JANUSLY_GITHUB_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: TOOL_APPROVAL_POLICY_KEY,
        category: "integrations",
        description: "Comma-separated built-in tool names (http.request included) that need a person's approval before every call in any workflow; report and digest deliveries of a listed tool are refused, while alert notifications are not held back. Change it one tool at a time through POST /org/tool-approval-policy. When approvals.requireSecondPerson is true, nobody who caused the call can approve it.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::ToolApprovalPolicy,
    },
    Definition {
        key: APPROVALS_REQUIRE_SECOND_PERSON_KEY,
        category: "integrations",
        description: "Require someone other than the requester or agent creator to approve tool-approval requests and semantic recovery fixes. Defaults to false for solo operators and small teams; set true for strict dual-control. Human authentication is always required regardless of this setting. NO env fallback: each tenant opts in through the admin API.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "webhook.rateLimitPerMin",
        category: "integrations",
        description: "Per-org webhook.send tool calls per minute.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(120.0),
        env_keys: &["JANUSLY_WEBHOOK_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "pdf.rateLimitPerMin",
        category: "integrations",
        description: "Per-org pdf.generate tool calls per minute.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(30.0),
        env_keys: &["JANUSLY_PDF_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "db.rateLimitPerMin",
        category: "integrations",
        description: "Per-org db.schema.describe / db.query.* tool calls per minute.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(60.0),
        env_keys: &["JANUSLY_DB_TOOL_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "http.rateLimitPerMin",
        category: "integrations",
        description: "Per-org, per-credential HTTP node auth resolutions per minute (bucket `http.auth.<credentialName>`).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(600.0),
        env_keys: &["JANUSLY_HTTP_RATE_LIMIT_PER_MIN"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(60000.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: true,
        validator: CustomValidator::None,
    },
    Definition {
        key: "objectstore.provider",
        category: "objectstore",
        description: "Object-store backend used by pdf.generate. Provider credentials still come from env.",
        value_type: ValueType::String,
        default: DefaultVal::Str("noop"),
        env_keys: &["JANUSLY_OBJECT_STORE_PROVIDER"],
        allowed_values: &["s3", "local", "noop"],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "auth.allowedEmailDomains",
        category: "auth",
        description: "Comma-separated list of email domains permitted to authenticate into this org (e.g. \"acme.com,partner.com\"). Empty = no restriction. The membership resolver rejects any principal whose email domain is not in the list. Applies to both Supabase JWT logins and post-callback SSO sessions \u{2014} defense in depth against an IdP that surfaces users from unintended domains.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "auth.mfaRequired",
        category: "auth",
        description: "Marker only \u{2014} Janusly stores the requirement for policy visibility but does not block logins. Actual MFA enforcement happens at the identity provider (Okta, Azure AD, etc.). When set, the policy evaluator logs a server-side warning if the principal lacks a verifiable MFA hint.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "auth.sessionTtlSeconds",
        category: "auth",
        description: "Per-org override for the WorkOS browser-session TTL (in seconds). Range 300..86400 (5 minutes..24 hours). Default 28800 (8 hours). The SSO callback reads this when it creates the revocable server-side session, so changing it only affects newly-created sessions.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(28800.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(300.0),
        max: Some(86400.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "memory.enabled",
        category: "memory",
        description: "Tenant master switch for persistent cross-run memory. Required true (alongside JANUSLY_MEMORY_ENABLED=true at the process level) for any memory write. NO env fallback by design \u{2014} each tenant must opt in explicitly via the admin API. Defaults to false (off). See docs/memory-policy.md.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "memory.allowedKinds",
        category: "memory",
        description: "Comma-separated list of memory kinds eligible for write in this org. Closed enum: recovery_rationale, run_summary, runbook_fragment, patch_rationale, generated_workflow, workflow_vector, agent_episode. Empty = no kinds enabled (memory feature is on but no writes accepted yet). See docs/memory-policy.md.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::MemoryAllowedKinds,
    },
    Definition {
        key: "memory.retentionDaysByKind",
        category: "memory",
        description: "JSON-encoded per-kind retention override (e.g. {\"recovery_rationale\":180,\"run_summary\":90}). Empty = use the per-kind defaults from docs/memory-policy.md. Each value is a positive integer day count bounded by the per-kind maximum from the policy table. `retention.memoryEntriesDays`, when set, is an upper bound over every kind.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::MemoryRetentionDaysByKind,
    },
    Definition {
        key: "memory.recallMaxEntries",
        category: "memory",
        description: "Hard cap on the number of memory entries returned per recall call. Range 1..32, default 8. See docs/memory-policy.md.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(8.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(32.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "memory.recallMaxBytes",
        category: "memory",
        description: "Hard cap on the total bytes returned per recall call. Range 1024..65536 (1 KiB..64 KiB), default 8192. See docs/memory-policy.md.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(8192.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(1024.0),
        max: Some(65536.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "memory.embeddingModel",
        category: "memory",
        description: "Ollama model id used to compute embeddings for memory entries. An explicit empty tenant value selects the built-in bge-m3 model; an absent or invalid tenant value falls back to JANUSLY_EMBEDDING_MODEL. Stored on each entry for explicit re-embedding when the model changes. See docs/memory-policy.md.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &["JANUSLY_EMBEDDING_MODEL"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::MemoryEmbeddingModel,
    },
    Definition {
        key: "memory.embeddingBaseUrl",
        category: "memory",
        description: "Base URL of the embedding service when the operator runs an external instance (e.g. a remote Ollama box). An explicit empty tenant value selects the built-in http://ollama:11434 URL; an absent or invalid tenant value falls back to OLLAMA_BASE_URL. A value set here is org-admin input, so the embedding fetch enforces the outbound SSRF policy (validation + DNS pinning); only the operator env default may point at private infrastructure.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &["OLLAMA_BASE_URL"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::MemoryEmbeddingBaseUrl,
    },
    Definition {
        key: "autoHealing.enabled",
        category: "auto-healing",
        description: "Tenant master switch for supervised auto-healing. Required true (alongside JANUSLY_AUTO_HEALING_ENABLED=true at the process level) for the background scanner to consider this org's DLQ rows. NO env fallback by design \u{2014} each tenant must opt in explicitly via the admin API. Defaults to false (off); the scanner skips every step before reading the recent DLQ window.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "autoHealing.autoApply",
        category: "auto-healing",
        description: "Reserved setting; currently has no effect. Validated auto-healing proposals require explicit operator application. Enabling this key does not authorize automatic writes.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "autoHealing.maxAttemptsPerSignature",
        category: "auto-healing",
        description: "Loop-breaker ceiling: the same normalized failure signature can be auto-healed at most this many times inside the loop window. The count is over prior auto_healing_runs rows for (orgId, signature) and is captured at diagnose time. Range 1..10, default 3.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(3.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(10.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "autoHealing.loopWindowDays",
        category: "auto-healing",
        description: "Loop-breaker window in days: prior auto_healing_runs rows for (orgId, signature) older than this are not counted against the per-signature cap. Range 1..90, default 14.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(14.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(90.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "recovery.autoCreateItems",
        category: "recovery",
        description: "Tenant switch for automatic recovery item creation when a DLQ row is inserted. Defaults to true so the ownership workflow is on for existing tenants; operators can disable it per org through the closed org config catalog.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(true),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "recovery.debounceWindowSeconds",
        category: "recovery",
        description: "Failure-storm debounce window. A new DLQ entry sharing (orgId, workflowId, errorSignature) with a still-open recovery item whose last occurrence is within this many seconds attaches as a child occurrence instead of spawning a new incident. Default 300; recommended operating range 30..3600; 0 disables debounce (one item per DLQ row). Non-zero values below 30 are clamped up to 30 by the engine.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(300.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(3600.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "recovery.slaPolicies",
        category: "recovery",
        description: "Per-severity recovery SLA targets, in minutes, as a JSON object keyed by severity (p1..p4) \u{2014} e.g. {\"p1\":30,\"p2\":120}. Sets each incident's slaTargetAt at creation (createdAt + minutes), shown on the recovery item; no alert is sent when the target passes. Empty string (default) uses the built-in defaults (p1=60, p2=240, p3=1440, p4=10080 minutes). A partial map is allowed \u{2014} omitted severities keep their default. Per-severity range 1..43200 minutes (30 days, matching the per-item override cap). A per-item slaTargetAtOverrideIso at acknowledge/escalate still wins over this.",
        value_type: ValueType::String,
        default: DefaultVal::Str(""),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: true,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::RecoverySlaPolicies,
    },
    Definition {
        key: "value.hourlyCost",
        category: "value",
        description: "Operator-supplied 'engineer hourly cost' assumption used by the Value Dashboard's dollar-savings estimate. Pure assumption: Janusly never measures payroll. Range 0..2000, default 50 (USD-equivalent; currency formatting is locale-driven on the client). Fractional values supported so $125.75 doesn't silently truncate to $125. Every dollar surface in the UI carries an 'estimate' badge linking back to this knob.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(50.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(2000.0),
        allow_empty: false,
        fractional: true,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "value.minutesSavedPerRecovery",
        category: "value",
        description: "Operator-supplied 'minutes saved per resolved failure' assumption used by the Value Dashboard. Drives hours-saved + dollar-saved estimates via clustersResolved * value / 60 * hourlyCost. Range 0..480, default 30. Tune to match the operator's manual-triage baseline measured during the private-beta MTTR experiment.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(30.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(480.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "value.baselineMttrSeconds",
        category: "value",
        description: "Operator-supplied 'pre-Janusly MTTR' baseline (seconds) used by the Value Dashboard's before/after comparison. Default 0 is the sentinel for 'baseline not measured yet' \u{2014} the dashboard renders 'Awaiting private-beta data' in the 'Before' slot until the operator sets a real value (typically after the discovery call with a design partner). Range 0..86400 (one day).",
        value_type: ValueType::Number,
        default: DefaultVal::Num(0.0),
        env_keys: &[],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(86400.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.runEventsDays",
        category: "retention",
        description: "Days of run-event history (`run_events`) kept before the daily retention sweep purges them, scoped to this org. Run timelines older than this are deleted unless a per-row `holdUntil` legal hold is in force. Range 7..365, default 90.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(90.0),
        env_keys: &["JANUSLY_RETENTION_RUN_EVENTS_DAYS"],
        allowed_values: &[],
        min: Some(7.0),
        max: Some(365.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: RETENTION_ARCHIVE_RUN_EVENTS_KEY,
        category: "retention",
        description: "Export expiring run events to the configured object store as JSONL before the retention sweep deletes them. Enabling this option requires a configured non-noop JANUSLY_OBJECT_STORE_PROVIDER; if archival is already enabled while the store is noop, the sweep skips run_events deletion for that org and warns once per pass without blocking other organizations. Objects land under orgs/<orgId>/archive/run-events/. Defaults to false.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(false),
        env_keys: &["JANUSLY_RETENTION_ARCHIVE_RUN_EVENTS"],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.auditLogsDays",
        category: "retention",
        description: "Days of audit-log history (`audit_logs`) kept for this org before the daily retention sweep purges them. The floor is 30 days but the default is 365 to satisfy common compliance evidence windows; a per-row `holdUntil` legal hold exempts rows referenced by an active investigation. Range 30..730, default 365.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(365.0),
        env_keys: &["JANUSLY_RETENTION_AUDIT_LOGS_DAYS"],
        allowed_values: &[],
        min: Some(30.0),
        max: Some(730.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.usageEventsDays",
        category: "retention",
        description: "Days of usage-event history (`usage_events`) kept for this org before the daily retention sweep purges them. Drives billing/value-dashboard rollups, so the floor is 30 days. Events of the current calendar month are always kept, because the monthly AI budget counts them. A per-row `holdUntil` legal hold exempts a row. Range 30..365, default 90.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(90.0),
        env_keys: &["JANUSLY_RETENTION_USAGE_EVENTS_DAYS"],
        allowed_values: &[],
        min: Some(30.0),
        max: Some(365.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.deadLettersDays",
        category: "retention",
        description: "Days a settled dead letter (`replayed` or `resolved`) is kept for this org before the daily retention sweep purges it, by `created_at`. Open dead letters never age out: the recovery queue is operator-owned until it is acted on. Range 30..730, default 180.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(180.0),
        env_keys: &["JANUSLY_RETENTION_DEAD_LETTERS_DAYS"],
        allowed_values: &[],
        min: Some(30.0),
        max: Some(730.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.runsDays",
        category: "retention",
        description: "Days of terminal run history (`runs`, `run_nodes`, `run_loop_items`, `run_wakeups`, `run_event_sequences`, `run_start_idempotency`, `trigger_events`, `run_actors`, `run_summary_memory_jobs`, `tool_approval_requests`, `workflow_rollout_outcomes`) kept for this org before the daily retention sweep purges them, by `created_at`, together with the stored email attachments and generated PDFs of those runs. Active/paused runs, runs with open dead letters or open recovery cases, runs with active `run_events` legal holds, and runs whose events are still inside `retention.runEventsDays` never age out. Range 30..730, default 180.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(180.0),
        env_keys: &["JANUSLY_RETENTION_RUNS_DAYS"],
        allowed_values: &[],
        min: Some(30.0),
        max: Some(730.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.recoveryFeedbackDays",
        category: "retention",
        description: "Days of recovery-feedback history (`recovery_feedback`) kept for this org before the daily retention sweep purges them. The labeled accept/reject signal feeds the AI patch loop, so the floor is 30 days. A per-row `holdUntil` legal hold exempts a row. Historical `recovery_feedback_health` freshness aggregates persist after raw feedback rows are purged. Range 30..365, default 180.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(180.0),
        env_keys: &["JANUSLY_RETENTION_RECOVERY_FEEDBACK_DAYS"],
        allowed_values: &[],
        min: Some(30.0),
        max: Some(365.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "retention.memoryEntriesDays",
        category: "retention",
        description: "Optional age ceiling, in days by `created_at`, over every memory entry (`memory_entries`) of this org. The daily retention sweep always purges an entry once its per-kind `retain_until` passes (docs/memory-policy.md); with a ceiling set, whichever fires first wins. A per-row `holdUntil` legal hold exempts a row. Default 0 sets no ceiling; otherwise 7..730.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(0.0),
        env_keys: &["JANUSLY_RETENTION_MEMORY_ENTRIES_DAYS"],
        allowed_values: &[],
        min: Some(0.0),
        max: Some(730.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::MemoryEntriesDays,
    },
    Definition {
        key: "retention.deletedWorkflowsDays",
        category: "retention",
        description: "Days a soft-deleted workflow (DELETE /workflows/:id sets `deletedAt`) is kept before the daily retention sweep HARD-purges it + its versions + metadata, by `deleted_at`. This is the recovery window: within it, POST /workflows/:id/restore brings the workflow back. Range 1..365, default 30.",
        value_type: ValueType::Number,
        default: DefaultVal::Num(30.0),
        env_keys: &["JANUSLY_RETENTION_DELETED_WORKFLOWS_DAYS"],
        allowed_values: &[],
        min: Some(1.0),
        max: Some(365.0),
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
    Definition {
        key: "onboarding.enabled",
        category: "onboarding",
        description: "Tenant switch for the \"first recovered run\" onboarding checklist banner. Defaults to true so the guided flow is on; set false to hide the banner for this org (e.g. once the team is past onboarding). Disabling makes GET /onboarding skip all milestone derivation and return a hidden state \u{2014} flipping it back on resumes from the org's derived progress.",
        value_type: ValueType::Boolean,
        default: DefaultVal::Bool(true),
        env_keys: &[],
        allowed_values: &[],
        min: None,
        max: None,
        allow_empty: false,
        fractional: false,
        reject_fractional: false,
        validator: CustomValidator::None,
    },
];

pub fn get_definition(key: &str) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|d| d.key == key)
}

pub fn normalize(def: &Definition, value: &Value) -> Result<Value, String> {
    let normalized = match def.value_type {
        ValueType::Boolean => {
            let Some(b) = value.as_bool() else {
                return Err(format!("{} must be a boolean", def.key));
            };
            Value::Bool(b)
        }
        ValueType::Number => {
            let Some(typed) = value.as_f64() else {
                return Err(format!("{} must be a finite number", def.key));
            };
            if !typed.is_finite() {
                return Err(format!("{} must be a finite number", def.key));
            }
            if def.reject_fractional && typed.trunc() != typed {
                return Err(format!("{} must be an integer", def.key));
            }
            let n = if def.fractional { typed } else { typed.floor() };
            if let Some(min) = def.min
                && n < min
            {
                return Err(format!("{} must be >= {}", def.key, trim_float(min)));
            }
            if let Some(max) = def.max
                && n > max
            {
                return Err(format!("{} must be <= {}", def.key, trim_float(max)));
            }
            json_number(n)
        }
        ValueType::String => {
            let Some(typed) = value.as_str() else {
                return Err(format!("{} must be a string", def.key));
            };
            let trimmed = typed.trim();
            if trimmed.is_empty() {
                if def.allow_empty {
                    Value::String(String::new())
                } else {
                    return Err(format!("{} must be a non-empty string", def.key));
                }
            } else {
                if matches_forbidden_value(trimmed) {
                    return Err(format!("{} must not contain secret-like values", def.key));
                }
                if !def.allowed_values.is_empty() && !def.allowed_values.contains(&trimmed) {
                    return Err(format!(
                        "{} must be one of: {}",
                        def.key,
                        def.allowed_values.join(", ")
                    ));
                }
                Value::String(trimmed.to_owned())
            }
        }
    };

    run_custom_validator(def.validator, &normalized)?;
    Ok(normalized)
}

fn run_custom_validator(validator: CustomValidator, normalized: &Value) -> Result<(), String> {
    match validator {
        CustomValidator::None => Ok(()),
        CustomValidator::AnthropicModelId => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "ai.anthropic.model must be a string".to_owned())?;
            if normalize_model_id(text).is_none() {
                return Err(format!(
                    "ai.anthropic.model must be a lowercase Anthropic model id of at most {MAX_MODEL_ID_BYTES} bytes"
                ));
            }
            Ok(())
        }
        CustomValidator::AiOperatorGuidance => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "ai.operatorGuidance must be a string".to_owned())?;
            if text.len() > GUIDANCE_SCOPE_MAX_BYTES {
                return Err("ai.operatorGuidance exceeds 8 KiB cap".to_owned());
            }
            if contains_guidance_secret(text) {
                return Err("ai.operatorGuidance must not contain secret-like values".to_owned());
            }
            Ok(())
        }
        CustomValidator::CloudflareAccountId => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "email.cloudflareAccountId must be a string".to_owned())?;
            if !text.is_empty() && !CLOUDFLARE_ACCOUNT_ID_PATTERN.is_match(text) {
                return Err(
                    "email.cloudflareAccountId must be a 32-character hexadecimal Cloudflare account id"
                        .to_owned(),
                );
            }
            Ok(())
        }
        CustomValidator::ToolApprovalPolicy => {
            let text = normalized
                .as_str()
                .ok_or_else(|| format!("{TOOL_APPROVAL_POLICY_KEY} must be a string"))?;
            let mut names = HashSet::new();
            for entry in text.split(',') {
                let name = entry.trim();
                if name.is_empty() {
                    continue;
                }
                if name.len() > 80 || !TOOL_NAME_PATTERN.is_match(name) {
                    return Err(format!(
                        "{TOOL_APPROVAL_POLICY_KEY} entry {name:?} is not a tool name"
                    ));
                }
                names.insert(name);
            }
            if names.len() > 64 {
                return Err(format!(
                    "{TOOL_APPROVAL_POLICY_KEY} lists more than 64 tools"
                ));
            }
            Ok(())
        }
        CustomValidator::MemoryAllowedKinds => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "memory.allowedKinds must be a string".to_owned())?;
            for entry in text.split(',') {
                let kind = entry.trim();
                if !kind.is_empty() && !MEMORY_KINDS.contains(&kind) {
                    return Err(format!(
                        "memory.allowedKinds entry {:?} is not one of: {}",
                        kind,
                        MEMORY_KINDS.join(", ")
                    ));
                }
            }
            Ok(())
        }
        CustomValidator::MemoryRetentionDaysByKind => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "memory.retentionDaysByKind must be a string".to_owned())?;
            if text.is_empty() {
                return Ok(());
            }
            let parsed: Value = serde_json::from_str(text)
                .map_err(|_| "memory.retentionDaysByKind must be valid JSON".to_owned())?;
            let Some(obj) = parsed.as_object() else {
                return Err("memory.retentionDaysByKind must be a JSON object".to_owned());
            };
            for (kind, raw_days) in obj {
                let Some(max_days) = max_memory_retention_days(kind) else {
                    return Err(format!(
                        "memory.retentionDaysByKind key {:?} is not one of: {}",
                        kind,
                        MEMORY_KINDS.join(", ")
                    ));
                };
                let Some(days) = raw_days.as_f64() else {
                    return Err(format!(
                        "memory.retentionDaysByKind[{kind:?}] must be a positive integer"
                    ));
                };
                if days.trunc() != days || days <= 0.0 {
                    return Err(format!(
                        "memory.retentionDaysByKind[{kind:?}] must be a positive integer"
                    ));
                }
                if days > max_days as f64 {
                    return Err(format!(
                        "memory.retentionDaysByKind[{kind:?}] must be <= {max_days}"
                    ));
                }
            }
            Ok(())
        }
        CustomValidator::MemoryEmbeddingModel => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "memory.embeddingModel must be a string".to_owned())?;
            if !text.is_empty() && (text.len() > 256 || !EMBEDDING_MODEL_PATTERN.is_match(text)) {
                return Err(
                    "memory.embeddingModel must be a model id of at most 256 bytes".to_owned(),
                );
            }
            Ok(())
        }
        CustomValidator::MemoryEmbeddingBaseUrl => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "memory.embeddingBaseUrl must be a string".to_owned())?;
            if text.is_empty() {
                return Ok(());
            }
            if text.len() > 2048 {
                return Err("memory.embeddingBaseUrl must be at most 2048 bytes".to_owned());
            }
            let parsed = Url::parse(text).ok();
            let valid = parsed.as_ref().is_some_and(|u| {
                (u.scheme() == "http" || u.scheme() == "https")
                    && u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()
            });
            if !valid {
                return Err(
                    "memory.embeddingBaseUrl must be an absolute HTTP(S) base URL without credentials, query, or fragment"
                        .to_owned(),
                );
            }
            Ok(())
        }
        CustomValidator::RecoverySlaPolicies => {
            let text = normalized
                .as_str()
                .ok_or_else(|| "recovery.slaPolicies must be a string".to_owned())?;
            if text.is_empty() {
                return Ok(());
            }
            let parsed: Value = serde_json::from_str(text)
                .map_err(|_| "recovery.slaPolicies must be valid JSON".to_owned())?;
            let Some(obj) = parsed.as_object() else {
                return Err("recovery.slaPolicies must be a JSON object".to_owned());
            };
            for (sev, raw_minutes) in obj {
                if !matches!(sev.as_str(), "p1" | "p2" | "p3" | "p4") {
                    return Err(format!(
                        "recovery.slaPolicies key {sev:?} is not one of: p1, p2, p3, p4"
                    ));
                }
                let Some(minutes) = raw_minutes.as_f64() else {
                    return Err(format!(
                        "recovery.slaPolicies[{sev:?}] must be an integer number of minutes"
                    ));
                };
                if minutes.trunc() != minutes {
                    return Err(format!(
                        "recovery.slaPolicies[{sev:?}] must be an integer number of minutes"
                    ));
                }
                if !(1.0..=43_200.0).contains(&minutes) {
                    return Err(format!(
                        "recovery.slaPolicies[{sev:?}] must be between 1 and 43200 minutes"
                    ));
                }
            }
            Ok(())
        }
        CustomValidator::MemoryEntriesDays => {
            if let Some(days) = normalized.as_f64()
                && days != 0.0
                && days < 7.0
            {
                return Err(
                    "retention.memoryEntriesDays must be 0 (no ceiling) or between 7 and 730"
                        .to_owned(),
                );
            }
            Ok(())
        }
    }
}

pub fn resolve_all<F: Fn(&str) -> Option<String>>(
    tenant_rows: &HashMap<String, Value>,
    lookup_env: &F,
) -> Vec<ResolvedEntry> {
    DEFINITIONS
        .iter()
        .map(|def| {
            let (value, source) = resolve_one(def, tenant_rows, lookup_env);
            ResolvedEntry { def, value, source }
        })
        .collect()
}

pub fn resolve_one<F: Fn(&str) -> Option<String>>(
    def: &Definition,
    tenant_rows: &HashMap<String, Value>,
    lookup_env: &F,
) -> (Value, &'static str) {
    if let Some(raw) = tenant_rows.get(def.key)
        && let Ok(v) = normalize(def, raw)
    {
        return (v, "tenant");
    }
    for env_key in def.env_keys {
        if let Some(raw) = lookup_env(env_key)
            && !raw.is_empty()
            && let Some(v) = parse_env(def, &raw)
        {
            return (v, "env");
        }
    }
    (def.default.to_json(), "default")
}

fn parse_env(def: &Definition, raw: &str) -> Option<Value> {
    let candidate = match def.value_type {
        ValueType::Boolean => match raw {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => return None,
        },
        ValueType::Number => {
            let parsed = raw.trim().parse::<f64>().ok()?;
            json_number(parsed)
        }
        ValueType::String => Value::String(raw.to_owned()),
    };
    normalize(def, &candidate).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_keys_are_unique_and_non_empty() {
        let mut keys = HashSet::new();
        for def in DEFINITIONS {
            assert!(keys.insert(def.key), "duplicate key {}", def.key);
        }
        assert!(DEFINITIONS.len() >= 70);
    }

    #[test]
    fn layered_resolution_prefers_tenant_then_env_then_default() {
        let def = get_definition("ai.timeoutMs").unwrap();
        let mut tenant = HashMap::new();
        let env = |k: &str| {
            if k == "JANUSLY_LLM_TIMEOUT_MS" {
                Some("45000".to_owned())
            } else {
                None
            }
        };
        let (v_env, s_env) = resolve_one(def, &tenant, &env);
        assert_eq!(s_env, "env");
        assert_eq!(v_env, serde_json::json!(45000));

        tenant.insert("ai.timeoutMs".to_owned(), serde_json::json!(12000));
        let (v_tenant, s_tenant) = resolve_one(def, &tenant, &env);
        assert_eq!(s_tenant, "tenant");
        assert_eq!(v_tenant, serde_json::json!(12000));

        let no_env = |_: &str| None;
        let (v_def, s_def) = resolve_one(def, &HashMap::new(), &no_env);
        assert_eq!(s_def, "default");
        assert_eq!(v_def, serde_json::json!(30000));
    }

    #[test]
    fn validates_anthropic_model_pricing_and_overrides() {
        let no_env = |_: &str| None;
        assert!(validate_model_for_save("claude-sonnet-5-5", &no_env).is_ok());
        let err = validate_model_for_save("claude-future-9", &no_env).unwrap_err();
        assert!(err.contains("JANUSLY_LLM_PRICE_CLAUDE_FUTURE_9"));

        let with_override = |k: &str| {
            if k == "JANUSLY_LLM_PRICE_CLAUDE_FUTURE_9" {
                Some("1,5,1.25,0.1".to_owned())
            } else {
                None
            }
        };
        assert!(validate_model_for_save("claude-future-9", &with_override).is_ok());
    }

    #[test]
    fn rejects_secret_shapes_in_guidance_and_strings() {
        let def = get_definition("ai.operatorGuidance").unwrap();
        let fake_jwt = format!(
            "eyJ{}.eyJ{}.sig{}",
            "a".repeat(12),
            "b".repeat(12),
            "c".repeat(12)
        );
        assert!(normalize(def, &Value::String(fake_jwt)).is_err());
        assert!(normalize(def, &Value::String("Prefer concise summaries.".to_owned())).is_ok());
    }
}
